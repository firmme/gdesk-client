import Foundation
import XCTest
#if canImport(UIKit) && canImport(SwiftUI)
import UIKit
import SwiftUI
#endif
@testable import GDesk

/// Offline Swift controller/FS integration. Peer replies here are test messages,
/// not proof of a real-device QUIC login. The Rust suite covers wire transfers.
final class FilesParityTests:XCTestCase {
    private static func tmp()throws->URL {
        let u=FileManager.default.temporaryDirectory.appendingPathComponent("gdesk-files-test-"+UUID().uuidString,isDirectory:true)
        try FileManager.default.createDirectory(at:u,withIntermediateDirectories:true);return u
    }
    private static func json(_ object:Any)throws->String{
        let data=try JSONSerialization.data(withJSONObject:object)
        return String(decoding:data,as:UTF8.self)
    }
    @MainActor private func launch(_ m:FilesModel,_ files:[String]=[],more:Bool=false)throws {
        m.event("fileReady",try Self.json(["version":2,"platform":"macos","home":"/Users/test","roots":["/"]]))
        try page(m,"/Users/test",files,more:more)
    }
    @MainActor private func page(_ m:FilesModel,_ dir:String,_ files:[String],at offset:Int=0,more:Bool=false)throws{
        m.event("filePage",try Self.json(["dir":dir,"total":offset+files.count+(more ? 1:0),"offset":offset,
            "append":offset>0,"has_more":more,"entries":files.map{["name":$0,"is_dir":false,"size":8192] as [String:Any]}]))
    }
    @MainActor private func wait(_ condition:()->Bool)async throws{
        let deadline=Date().addingTimeInterval(5)
        while !condition() && Date()<deadline{try await Task.sleep(nanoseconds:10_000_000)}
        XCTAssertTrue(condition())
    }
    private func cmd(_ s:String)throws->[String:Any]{try XCTUnwrap(try JSONSerialization.jsonObject(with:Data(s.utf8)) as? [String:Any])}

    func testWindowsUnixAndUNCBreadcrumbsAndLoneSeparators(){
        let win=RemoteFilePath(windows:true),mac=RemoteFilePath(windows:false)
        XCTAssertEqual(win.crumbs(#"C:\Users\甲"#).map(\.path),[#"C:\"#,#"C:\Users"#,#"C:\Users\甲"#])
        XCTAssertEqual(win.crumbs(#"\\NAS\share\中文 1"#).map(\.path),[#"\\NAS\share\"#,#"\\NAS\share\中文 1"#])
        XCTAssertEqual(win.joined("D:/","屏幕 快照.png"),#"D:\屏幕 快照.png"#)
        XCTAssertEqual(mac.crumbs("/Users/test/文稿").map(\.path),["/","/Users","/Users/test","/Users/test/文稿"])
        XCTAssertNil(mac.joined("/Users/test","../private"));XCTAssertNil(mac.canonical("/Users/test/../../private"))
        XCTAssertNil(win.canonical("C:not-absolute"));XCTAssertNil(win.canonical(#"\\?\C:\x"#))
        for n in ["","..",".","a/b","a\\b","bad\0name","half.gdesk-part","half.gdesk-part.meta"]{
            XCTAssertFalse(RemoteFilePath.safeLeaf(n),n)
        }
    }

    @MainActor func testDirectoryRequestsSerializedAndPagedWithGlobalSort()throws {
        var wire=[String]();let m=FilesModel{wire.append($0);return true}
        try launch(m,["A","B"],more:true);XCTAssertEqual(m.dir,"/Users/test")
        m.loadMore();m.loadMore();XCTAssertEqual(wire.count,1)
        var q=try cmd(wire[0]);XCTAssertEqual(q["offset"] as? Int,2);XCTAssertEqual(q["limit"] as? Int,200)
        try page(m,"/stale",["gone"],at:2);XCTAssertEqual(m.entries.map(\.name),["A","B"])
        try page(m,"/Users/test",["C"],at:2);XCTAssertEqual(m.entries.map(\.name),["A","B","C"])
        m.go("/first");m.go("/second");XCTAssertEqual(wire.count,2)
        try page(m,"/first",["notCurrent"]);XCTAssertFalse(m.entries.map(\.name).contains("notCurrent"))
        q=try cmd(try XCTUnwrap(wire.last));XCTAssertEqual(q["dir"] as? String,"/second")
        try page(m,"/second",["remote"]);m.sort(.modified)
        q=try cmd(try XCTUnwrap(wire.last));XCTAssertEqual(q["column"] as? String,"Modified");XCTAssertEqual(q["ascending"] as? Bool,false)
        try page(m,"/second",["new"]);m.go(m.home);try page(m,"/Users/test",["home"]);XCTAssertEqual(m.dir,"/Users/test")
    }

    @MainActor func testMutationsNeverEscapeCurrentRemoteDirectoryAndDisconnectDisablesThem()throws{
        var wire=[String]();let m=FilesModel{wire.append($0);return true};try launch(m,["a.txt"])
        let row=try XCTUnwrap(m.entries.first)
        m.mkdir("../bad");m.rename(row,to:"x/y");XCTAssertEqual(wire.count,0)
        m.mkdir("项目");XCTAssertEqual(try cmd(wire[0])["path"] as? String,"/Users/test/项目")
        m.event("fileNotice","已创建文件夹");try page(m,"/Users/test",["a.txt"])
        m.rename(row,to:"b.txt");let rename=try cmd(try XCTUnwrap(wire.last));XCTAssertEqual(rename["src"] as? String,"/Users/test/a.txt")
        XCTAssertEqual(rename["dst"] as? String,"/Users/test/b.txt")
        m.event("fileNotice","已重命名");try page(m,"/Users/test",["b.txt"]);m.delete(m.entries)
        XCTAssertEqual(try cmd(try XCTUnwrap(wire.last))["paths"] as? [String],["/Users/test/b.txt"])
        let count=wire.count;m.event("fileIncompatible","请更新对端");m.disconnected("断开");m.mkdir("after")
        XCTAssertEqual(wire.count,count);XCTAssertFalse(m.ready)
    }

    @MainActor func testPickerStageUploadDownloadExportRoundTrip()async throws{
        let root=try Self.tmp();defer{try? FileManager.default.removeItem(at:root)}
        let src=root.appendingPathComponent("测 试.bin")
        let bytes=Data((0..<(1024*1024+11)).map{UInt8(truncatingIfNeeded:$0*41)});try bytes.write(to:src)
        var wire=[String]();let m=FilesModel(scope:"account#local-test-peer",base:root){wire.append($0);return true}
        try launch(m,[src.lastPathComponent]);m.upload([src])
        try await wait{!wire.isEmpty};let put=try cmd(wire[0])
        XCTAssertEqual(put["op"] as? String,"upload");XCTAssertEqual(put["conflict"] as? String,"Ask")
        let item=try XCTUnwrap((put["items"] as? [[String:String]])?.first)
        let staged=URL(fileURLWithPath:try XCTUnwrap(item["local"]));XCTAssertTrue(FileVault.confined(staged,to:m.vault.uploadRoot))
        XCTAssertEqual(item["remote"],"/Users/test/测 试.bin");XCTAssertEqual(try Data(contentsOf:staged),bytes)
        m.download([try XCTUnwrap(m.entries.first)])
        try await wait{wire.count==2};let get=try cmd(wire[1]);XCTAssertEqual(get["op"] as? String,"download")
        let inbox=URL(fileURLWithPath:try XCTUnwrap(get["local_dir"] as? String),isDirectory:true)
        XCTAssertTrue(FileVault.confined(inbox,to:m.vault.downloadRoot))
        // Fixture copies bytes in place of the QUIC file host; staging and validation are production code.
        let result=inbox.appendingPathComponent(src.lastPathComponent)
        try FileManager.default.copyItem(at:staged,to:result)
        m.event("fileDownloadReady",try Self.json(["job_id":21,"local_path":result.path]))
        try await wait{m.exports[21] != nil}
        XCTAssertEqual(try Data(contentsOf:XCTUnwrap(m.exports[21])),bytes)
        m.event("fileDownloadReady",try Self.json(["job_id":22,"local_path":src.path]))
        try await wait{!m.error.isEmpty};XCTAssertNil(m.exports[22]);XCTAssertTrue(m.error.contains("暂存区"))
    }

    func testProviderFolderStagesEmptyDirsAndRejectsSymlinksWithoutReadingTargets()throws{
        let tmp=try Self.tmp();defer{try? FileManager.default.removeItem(at:tmp)}
        let fm=FileManager.default,v=FileVault(sessionID:UUID(),resumeScope:"scope",base:tmp)
        let tree=tmp.appendingPathComponent("文件夹",isDirectory:true)
        try fm.createDirectory(at:tree.appendingPathComponent("空",isDirectory:true),withIntermediateDirectories:true)
        try Data([1,7,255]).write(to:tree.appendingPathComponent("1.dat"))
        let b=try v.stage([tree],directory:"/",remote:.init(windows:false))
        XCTAssertEqual(Set(b.mkdirs),Set(["/文件夹","/文件夹/空"]));XCTAssertEqual(b.items.map(\.remote),["/文件夹/1.dat"])
        XCTAssertEqual(try Data(contentsOf:b.items[0].local),Data([1,7,255]))
        let link=tree.appendingPathComponent("refer");try fm.createSymbolicLink(at:link,withDestinationURL:tree.appendingPathComponent("1.dat"))
        XCTAssertThrowsError(try v.stage([tree],directory:"/",remote:.init(windows:false)))
        let entries=try fm.contentsOfDirectory(at:v.uploadRoot,includingPropertiesForKeys:nil)
        XCTAssertEqual(entries.count,1,"Failed staging cannot leave a cache tree")
        v.releaseBatch(b.folder);XCTAssertFalse(fm.fileExists(atPath:b.folder.path))
    }

    func testScopeConfinementAndExactFolderSnapshotExcludingStaleFiles()throws{
        let tmp=try Self.tmp();defer{try? FileManager.default.removeItem(at:tmp)}
        let a=FileVault(sessionID:UUID(),resumeScope:"1:abc",base:tmp),same=FileVault(sessionID:UUID(),resumeScope:"1:abc",base:tmp)
        let other=FileVault(sessionID:UUID(),resumeScope:"2:abc",base:tmp)
        XCTAssertEqual(a.downloadRoot,same.downloadRoot);XCTAssertNotEqual(a.downloadRoot,other.downloadRoot)
        XCTAssertNotEqual(a.uploadRoot,same.uploadRoot)
        let fm=FileManager.default,root=try a.destination("/Users/test").appendingPathComponent("folder",isDirectory:true)
        try fm.createDirectory(at:root.appendingPathComponent("sub"),withIntermediateDirectories:true)
        let current=root.appendingPathComponent("sub/new.txt"),stale=root.appendingPathComponent("old.txt")
        try Data([9,8,7,6]).write(to:current);try Data([99]).write(to:stale)
        let out=try a.snapshot(name:"folder",root:root,directories:[[],["sub"],["empty"]],files:[current])
        XCTAssertEqual(try Data(contentsOf:out.appendingPathComponent("sub/new.txt")),Data([9,8,7,6]))
        XCTAssertTrue(fm.fileExists(atPath:out.appendingPathComponent("empty").path))
        XCTAssertFalse(fm.fileExists(atPath:out.appendingPathComponent("old.txt").path))
        let link=root.appendingPathComponent("alias");try fm.createSymbolicLink(at:link,withDestinationURL:current)
        XCTAssertFalse(a.exportable(link));XCTAssertThrowsError(try a.snapshot(name:"folder",root:root,directories:[[".."]],files:[]))
    }

    @MainActor func testConflictRetryCancelAndClearMessages()throws{
        var sent=[String]();let m=FilesModel{sent.append($0);return true};try launch(m)
        var job:[String:Any]=["id":412,"direction":"upload","display_name":"照片.heic","total_bytes":12,"done_bytes":1,
            "speed_bps":0.0,"status":"conflict","conflict":["suggested_name":"照片 (1).heic"]]
        m.event("fileTransfers",try Self.json([job]));let j=try XCTUnwrap(m.jobs.first);XCTAssertEqual(j.id,412)
        m.resolve(j,"SaveAs",as:"../oops");XCTAssertTrue(sent.isEmpty)
        m.resolve(j,"SaveAs",as:"照片2.heic",all:true)
        let msg=try cmd(sent[0]);XCTAssertEqual(msg["op"] as? String,"conflict");XCTAssertEqual(msg["job_id"] as? Int,412)
        XCTAssertEqual(msg["decision"] as? String,"SaveAs");XCTAssertEqual(msg["save_as"] as? String,"照片2.heic");XCTAssertEqual(msg["apply_all"] as? Bool,true)
        m.cancel(j);XCTAssertEqual(try cmd(sent[1])["op"] as? String,"cancel")
        job["status"]="failed";m.event("fileJob",try Self.json(job))
        XCTAssertEqual(m.jobs.first?.status,"failed")
        job["id"]=999;m.event("fileJob",try Self.json(job));XCTAssertEqual(m.jobs.count,1)
        m.retry(try XCTUnwrap(m.jobs.first))
        XCTAssertEqual(try cmd(sent[2])["op"] as? String,"retry")
        m.clearFinished();XCTAssertEqual(try cmd(sent[3])["op"] as? String,"clear_finished")
    }

    @MainActor func testFolderExportAcceptsOnlyTheRequestedManifest()async throws {
        let root=try Self.tmp();defer{try? FileManager.default.removeItem(at:root)}
        var sent=[String]();let m=FilesModel(scope:"manifest-account:peer",base:root){sent.append($0);return true}
        try launch(m);m.refresh()
        m.event("filePage",try Self.json(["dir":m.home,"total":1,"offset":0,"has_more":false,
            "entries":[["is_dir":true,"name":"空目录"]]]))
        m.download(m.entries)
        try await wait{sent.count==2}
        let request=try XCTUnwrap(try cmd(sent[1])["request"] as? String)
        m.event("fileDownloadQueued",try Self.json(["request":UUID().uuidString,"name":"空目录","ids":[],"directories":[],"failed":false]))
        XCTAssertTrue(m.folders.isEmpty)
        m.event("fileDownloadQueued",try Self.json(["request":request,"name":"not-requested","ids":[],"directories":[],"failed":false]))
        XCTAssertTrue(m.folders.isEmpty)
        m.event("fileDownloadQueued",try Self.json(["request":request,"name":"空目录","ids":[],"directories":[["子目录"]],"failed":false]))
        let f=try XCTUnwrap(m.folders.first);XCTAssertTrue(m.folderCanExport(f))
        let out=try await m.snapshot(f);XCTAssertTrue(FileManager.default.fileExists(atPath:out.appendingPathComponent("子目录").path))
    }

    #if canImport(UIKit) && canImport(SwiftUI)
    /// Render the shipping SwiftUI file browser in an actual iOS application
    /// scene. No debug launch switch, identity, service login or mock transport
    /// route is added to the shipping target.
    @MainActor func testNativeFileBrowserDisplaysInApplicationScene()async throws {
        let root=try Self.tmp();defer{try? FileManager.default.removeItem(at:root)}
        let m=FilesModel(base:root){_ in true};try launch(m,["fixture-only.txt"])
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap{$0 as? UIWindowScene}.first)
        let previous=scene.windows.first(where:\.isKeyWindow), w=UIWindow(windowScene:scene)
        let screen=FilesBrowserContent(model:m,peer:"本地测试设备",connection:"已连接",onClose:{})
        let vc=UIHostingController(rootView:NavigationStack{screen})
        w.frame=scene.coordinateSpace.bounds;w.rootViewController=vc;w.makeKeyAndVisible()
        defer{w.isHidden=true;w.rootViewController=nil;previous?.makeKeyAndVisible()}
        func descendants<V:UIView>(_ root:UIView,_ type:V.Type)->[V]{
            (root as? V).map{[$0]} ?? root.subviews.flatMap{descendants($0,type)}
        }
        try await wait {
            vc.view.layoutIfNeeded()
            return descendants(vc.view,UINavigationBar.self).contains{$0.topItem?.title=="文件管理"} &&
                descendants(vc.view,UIScrollView.self).contains{$0.bounds.width>200 && $0.bounds.height>50}
        }
        XCTAssertTrue(vc.view.window===w)
        let image=UIGraphicsImageRenderer(bounds:w.bounds).image{_ in w.drawHierarchy(in:w.bounds,afterScreenUpdates:true)}
        let attachment=XCTAttachment(image:image);attachment.name="Disposable fixture: native Files browser";attachment.lifetime = .keepAlways
        add(attachment)
    }
    #endif
}
