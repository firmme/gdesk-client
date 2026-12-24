import Foundation
import UIKit
import UniformTypeIdentifiers
import ImageIO

enum DeskTransferError: Error, LocalizedError {
    case invalid(String)
    var errorDescription: String? { if case .invalid(let s)=self {return s};return nil }
}
/// File URLs from a remote peer are never used as local paths. Rust generates cache IDs
/// in a unique folder supplied at the moment the person taps “取回”. Only safe named copies
/// from that folder may be shared; original user files are never moved or deleted.
enum DeskTransfer {
    static let root = FileManager.default.urls(for:.cachesDirectory,in:.userDomainMask)[0].appendingPathComponent("GDeskTransfers",isDirectory:true)
    static func directory(_ use:String)throws->URL {
        let dir=root.appendingPathComponent(use+"-"+UUID().uuidString,isDirectory:true)
        try FileManager.default.createDirectory(at:dir,withIntermediateDirectories:true)
        return dir
    }
    static func reapOld() {
        let fm=FileManager.default
        let dirs=(try? fm.contentsOfDirectory(at:root,includingPropertiesForKeys:[.contentModificationDateKey],options:[.skipsHiddenFiles])) ?? []
        for d in dirs where ((try? d.resourceValues(forKeys:[.contentModificationDateKey]).contentModificationDate)?.timeIntervalSinceNow ?? 0) < -86400 { try? fm.removeItem(at:d) }
    }
    static func safe(_ name:String)->Bool {
        !name.isEmpty && name.utf8.count<=255 && name != "." && name != ".." && !name.contains("/") && !name.contains("\\")
        && !name.unicodeScalars.contains(where:{CharacterSet.controlCharacters.contains($0)})
    }
    /// Uses a user-selected document URL and preserves its declared leaf. No implicit pasteboard reads.
    static func stage(_ files:[URL],in directory:URL)throws->Data {
        guard (1...128).contains(files.count) else { throw DeskTransferError.invalid("请选择 1 至 128 个文件。") }
        var entries=[[String]](),total:Int64=0, names=Set<String>()
        for f in files {
            try Task.checkCancellation()
            let release=f.startAccessingSecurityScopedResource(); defer {if release {f.stopAccessingSecurityScopedResource()}}
            let name=f.lastPathComponent
            let value=try f.resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey,.fileSizeKey])
            guard f.isFileURL,safe(name),names.insert(name).inserted,value.isRegularFile==true,value.isSymbolicLink != true else {throw DeskTransferError.invalid("请选择普通文件，文件名不能重复。")}
            let dest=directory.appendingPathComponent(UUID().uuidString)
            guard FileManager.default.createFile(atPath:dest.path,contents:nil) else {throw DeskTransferError.invalid("无法准备文件。")}
            let out=try FileHandle(forWritingTo:dest);defer {try? out.close()}
            let input=try FileHandle(forReadingFrom:f);defer {try? input.close()}
            while let chunk=try input.read(upToCount:64*1024),!chunk.isEmpty {
                try Task.checkCancellation()
                total+=Int64(chunk.count);guard total<=2*1024*1024*1024 else{throw DeskTransferError.invalid("本次文件合计超过 2 GiB。")}
                try out.write(contentsOf:chunk)
            }
            entries.append([name,dest.path])
        }
        return try JSONEncoder().encode(entries)
    }
    static func received(_ payload:Data,in directory:URL)throws->[URL] {
        let entries=try JSONDecoder().decode([[String]].self,from:payload)
        guard (1...128).contains(entries.count) else {throw DeskTransferError.invalid("文件列表无效。")}
        let out=directory.appendingPathComponent("Shared",isDirectory:true)
        try FileManager.default.createDirectory(at:out,withIntermediateDirectories:false)
        var names=Set<String>(),urls=[URL]()
        for entry in entries {
            guard entry.count==2 else {throw DeskTransferError.invalid("文件记录无效。")}
            let (id,name)=(entry[0],entry[1])
            guard id.utf8.count==32,id.utf8.allSatisfy({ (48...57).contains($0)||(97...102).contains($0) }),
                  safe(name),names.insert(name).inserted else {throw DeskTransferError.invalid("不支持的文件名。")}
            let src=directory.appendingPathComponent(id), dst=out.appendingPathComponent(name)
            let attributes=try src.resourceValues(forKeys:[.isSymbolicLinkKey,.isRegularFileKey])
            guard attributes.isRegularFile==true,attributes.isSymbolicLink != true else {throw DeskTransferError.invalid("接收的文件无效。")}
            try FileManager.default.moveItem(at:src,to:dst)
            urls.append(dst)
        }
        return urls
    }
    static func safePNG(_ data:Data,maxBytes:Int=8*1024*1024,maxPixels:Int=20_000_000)->Bool {
        guard data.count<=maxBytes,data.starts(with:[137,80,78,71,13,10,26,10]),
              let source=CGImageSourceCreateWithData(data as CFData,nil),
              let p=CGImageSourceCopyPropertiesAtIndex(source,0,nil) as? [CFString:Any],
              let w=p[kCGImagePropertyPixelWidth] as? NSNumber,let h=p[kCGImagePropertyPixelHeight] as? NSNumber,
              w.intValue>0,h.intValue>0,w.intValue<=maxPixels/h.intValue else{return false}
        return true
    }
}
