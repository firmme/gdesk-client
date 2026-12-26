#if canImport(UIKit) && canImport(XCTest)
import Foundation
import Security
import UIKit
import XCTest
@testable import GDesk

final class PlatformTests: XCTestCase {
    @MainActor func testApprovedDeviceAtlasTiles() throws{
        XCTAssertEqual(DeskDeviceArtwork.tiles.count,9)
        let rendered=try DeskDeviceArtwork.tiles.map{tile in
            XCTAssertEqual(tile.cgImage?.width,192)
            XCTAssertEqual(tile.cgImage?.height,192)
            return try XCTUnwrap(tile.pngData())
        }
        XCTAssertEqual(Set(rendered).count,9,"Each approved hardware silhouette must be distinct")
        XCTAssertNil(DeskDeviceArtwork.image(nil))
        XCTAssertNil(DeskDeviceArtwork.image(9))
    }

    // This never opens the production service, uses a random keychain namespace on a
    // disposable simulator, and deletes only the records created by this test.
    func testIsolatedIdentityStableAndDeviceOnly() throws {
        #if targetEnvironment(simulator)
        let service1="fun.gblg.gdesk.ios.tests."+UUID().uuidString
        let service2="fun.gblg.gdesk.ios.tests."+UUID().uuidString
        func query(_ service:String)->[String:Any]{
            [kSecClass as String:kSecClassGenericPassword,kSecAttrService as String:service,
             kSecAttrAccount as String:"identity-v1",kSecAttrSynchronizable as String:false]
        }
        defer { SecItemDelete(query(service1) as CFDictionary);SecItemDelete(query(service2) as CFDictionary) }
        let first=try DeskIdentity.seed(service:service1), same=try DeskIdentity.seed(service:service1)
        XCTAssertEqual(first.count,32)
        XCTAssertTrue(first==same,"A restart must preserve the same device identity") // never embed seed bytes in assertion output.
        XCTAssertFalse(first==(try DeskIdentity.seed(service:service2)),"Fresh installation namespaces need distinct identities")
        var attributesQuery=query(service1);attributesQuery[kSecReturnAttributes as String]=true
        var result:CFTypeRef?
        XCTAssertEqual(SecItemCopyMatching(attributesQuery as CFDictionary,&result),errSecSuccess)
        let values=try XCTUnwrap(result as? [String:Any])
        XCTAssertEqual(values[kSecAttrAccessible as String] as? String,kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        #else
        throw XCTSkip("This identity test is intentionally simulator-only.")
        #endif
    }

    // Exercise the actually linked Rust bridge in an iOS process. These are
    // unstarted lifetimes, not thirty network reconnects. No real identity or
    // production address is passed to Rust, and start is never called.
    func testOfflineRustBridgeLifetime30Cycles() throws {
        XCTAssertEqual(gdesk_ios_abi_version(),1)
        var handles=Set<UInt64>()
        for i in 0..<30 {
            let seed=(0..<32).map { _ in UInt8.random(in:0...255) }
            let label=Array((i.isMultiple(of:2) ? "iPhone":"iPad").utf8)
            let h=seed.withUnsafeBufferPointer { b in label.withUnsafeBufferPointer { l in
                gdesk_ios_create(b.baseAddress,b.count,l.baseAddress,l.count,
                    { _,_,_,_,_,_,_ in XCTFail("Unstarted handle produced callback") },nil)
            }}
            guard h != 0 else { XCTFail("Unable to create Rust handle"); return }
            defer { _=gdesk_ios_destroy(h) }
            XCTAssertTrue(handles.insert(h).inserted,"Handle reused")
            let cmd=Array("login github".utf8)
            XCTAssertEqual(cmd.withUnsafeBufferPointer { gdesk_ios_send(h,$0.baseAddress,$0.count) },-2)
            XCTAssertEqual(gdesk_ios_stop(h),0)
        }
    }

    func testReceiveFilesPreservesNamesWithoutFollowingRemotePaths() throws {
        let root=FileManager.default.temporaryDirectory.appendingPathComponent("GDesk-native-"+UUID().uuidString,isDirectory:true)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:true)
        defer {try? FileManager.default.removeItem(at:root)}
        let id=String(repeating:"a",count:32), content=Data("offline fixture".utf8)
        try content.write(to:root.appendingPathComponent(id))
        let urls=try DeskTransfer.received(JSONEncoder().encode([[id,"示例.txt"]]),in:root)
        XCTAssertEqual(urls.count,1);XCTAssertEqual(urls[0].lastPathComponent,"示例.txt")
        XCTAssertEqual(urls[0].deletingLastPathComponent().standardizedFileURL,root.appendingPathComponent("Shared",isDirectory:true).standardizedFileURL)
        XCTAssertEqual(try Data(contentsOf:urls[0]),content)
        XCTAssertFalse(DeskTransfer.safe("目录/示例.txt"))
        XCTAssertFalse(DeskTransfer.safe(""));XCTAssertFalse(DeskTransfer.safe("目录\\示例.txt"))
    }

    @MainActor func testNewInstallDoesNotConnectUntilRequested() throws {
        let suite="fun.gblg.gdesk.ios.tests."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:suite));defer{defaults.removePersistentDomain(forName:suite)}
        let store=DeskStore(defaults:defaults)
        XCTAssertTrue(store.connection == .idle);XCTAssertFalse(store.isLoggedIn)
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
        XCTAssertTrue(store.localID.isEmpty);XCTAssertNil(store.session)
        store.assist(number:"BAD",code:"")
        XCTAssertNil(store.session);XCTAssertTrue(store.connection == .idle)
        XCTAssertNotNil(store.notice)
    }
}
#endif
