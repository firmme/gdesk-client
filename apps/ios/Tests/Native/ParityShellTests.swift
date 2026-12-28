#if canImport(UIKit) && canImport(XCTest)
import SwiftUI
import XCTest
import UIKit
@testable import GDesk

final class ParityShellTests:XCTestCase {
    #if DEBUG
    @MainActor func testCatalogSwitchWaitsForDismissalAndAppFrame() throws {
        let store=DeskStore()
        let h:UInt64=0
        var commands=[String]()
        store.offlineCommand={commands.append($0);return true}
        defer {store.endSession(reconnect:false)}
        store.session=DeskSession(target:"mac",name:"Mac",preferencesKey:"mac",kind:.desktop)
        store.setViewport(CGSize(width:402,height:874),scale:3)
        store.consumeBridgeEvent(h,#"screens {"screens":[[0,"Mac"]],"mac":true,"hot_switch":true}"#,Data())
        let chrome=DeskCatalogEntry(id:String(repeating:"a",count:64),name:"Chrome",icon_png:nil)
        store.pickerShown=true;store.pickerShowingApps=true;store.pickerApps=[chrome]
        store.chooseFromPicker(.application(chrome))
        XCTAssertFalse(store.pickerShown)
        XCTAssertFalse(commands.contains{$0.hasPrefix("switch-app ")})
        XCTAssertFalse(try XCTUnwrap(store.session).parking)
        let canvas=DeskSceneCanvas(bounds:CGRect(x:0,y:0,width:402,height:874),
            insets:UIEdgeInsets(top:62,left:0,bottom:34,right:0),scale:3)
        store.pickerDismissed(canvas:canvas)
        XCTAssertTrue(try XCTUnwrap(store.session).parking)
        let sent=commands.filter{$0.hasPrefix("switch-app ")}
        XCTAssertEqual(sent.count,1)
        XCTAssertTrue(try XCTUnwrap(sent.first).contains(#""height_px":2334"#))
        store.consumeBridgeEvent(h,"hot-app",Data())
        store.setViewport(CGSize(width:402,height:778),scale:3)
        store.consumeBridgeEvent(h,#"app-windows [{"id":55,"pid":7,"title":"Chrome","width":920,"height":740}]"#,Data())
        XCTAssertTrue(store.pickerShown)
        store.chooseFromPicker(.window(try XCTUnwrap(store.windows.first)))
        store.pickerDismissed()
        store.consumeBridgeEvent(h,#"app-ready {"title":"Chrome","interactive":true,"hot_switch":true,"virtual_display":true}"#,Data())
        XCTAssertTrue(try XCTUnwrap(store.session).app)
        XCTAssertFalse(store.inputEnabled)
        store.consumeBridgeEvent(h,"video 2 1204 2332 603 1167 1 96 1206 2334 320",Data())
        store.session?.presented=2
        XCTAssertTrue(store.inputEnabled)
        XCTAssertTrue(store.session?.app==true)
        XCTAssertNil(store.notice)
        store.consumeBridgeEvent(h,#"app-ready {"title":"Telegram","interactive":true,"focus_recovery":true,"hot_switch":true,"epoch":2}"#,Data())
        XCTAssertNil(store.session?.video)
        XCTAssertFalse(store.inputEnabled)
        store.consumeBridgeEvent(h,"video 3 1204 2332 603 1167 2 96 1206 2334 320",Data())
        store.session?.presented=3
        XCTAssertFalse(store.inputEnabled)
        store.consumeBridgeEvent(h,#"status {"Blocked":false}"#,Data())
        XCTAssertTrue(store.inputEnabled)
        store.consumeBridgeEvent(h,"switch-failed 无法移动窗口",Data())
        store.consumeBridgeEvent(h,"hot-desktop",Data())
        XCTAssertTrue(store.notice?.message.contains("无法移动窗口")==true)
        XCTAssertNil(store.session?.appLaunch)
        XCTAssertFalse(store.inputEnabled)
    }
    #endif

    /// Offline frames/host responses through the production reducer. No account or personal phone is used.
    @MainActor func testAndroidHostConsentDowngradeRotationAndPCIsolation()throws{
        let namespace="fun.gblg.gdesk.ios.tests.androidhost."+UUID().uuidString
        let d=try XCTUnwrap(UserDefaults(suiteName:namespace));defer{d.removePersistentDomain(forName:namespace)}
        let store=DeskStore(defaults:d)
        let peer="android-test"
        store.consumeBridgeEvent(0,"peers "+#"[{"id":"android-test","name":"Pixel","role":"android-host","online":true}]"#,Data())
        let device=try XCTUnwrap(store.devices.first)
        XCTAssertTrue(device.host?.isAndroidHost==true);XCTAssertFalse(device.host?.allows(.files) ?? true)
        for size in [CGSize(width:393,height:810),CGSize(width:820,height:1180)]{
            let details=UIHostingController(rootView:NavigationStack{DeviceDetails(deviceID:device.id)}.environmentObject(store))
            details.loadViewIfNeeded();details.view.frame=CGRect(origin:.zero,size:size);details.view.layoutIfNeeded()
            XCTAssertEqual(details.view.bounds.size,size)
        }
        // Unknown destination identified by negotiated Screens acknowledgement after connecting by number.
        var fixture=DeskSession(target:peer,name:"安卓",preferencesKey:peer,kind:.assist)
        fixture.requestedAndroid = .view;store.session=fixture
        let viewScreen=#"screens {"screens":[[0,"设备屏幕"]],"android_host":true,"android_access":"view","desktop_text_input":true,"hot_switch":true,"clipboard_bulk":true}"#
        store.consumeBridgeEvent(0,viewScreen,Data())
        store.consumeBridgeEvent(0,"video 1 720 1280",Data());store.session?.presented=1
        XCTAssertTrue(store.session?.android?.confirmedHost==true);XCTAssertFalse(store.inputEnabled)
        XCTAssertFalse(store.clipboardAvailable);XCTAssertFalse(store.session?.hotSwitch ?? true)
        XCTAssertTrue(store.session?.direct==true)
        store.consumeBridgeEvent(0,#"status {"AndroidAccess":"control"}"#,Data())
        XCTAssertFalse(store.inputEnabled) // delayed / unsolicited elevation in view mode
        store.session?.android?.request(.control)
        XCTAssertFalse(store.inputEnabled)
        store.consumeBridgeEvent(0,#"status {"AndroidAccess":"control"}"#,Data())
        XCTAssertTrue(store.inputEnabled);XCTAssertFalse(store.clipboardAvailable)
        store.consumeBridgeEvent(0,"video 2 1280 720",Data())
        XCTAssertFalse(store.inputEnabled) // previous frame geometry may not authorize a click after rotate
        store.session?.presented=2;XCTAssertTrue(store.inputEnabled)
        store.consumeBridgeEvent(0,#"status {"AndroidAccess":"view"}"#,Data())
        XCTAssertFalse(store.inputEnabled)
        store.consumeBridgeEvent(0,#"screens {"screens":[[0,"设备屏幕"]],"android_host":true,"android_access":"control"}"#,Data())
        XCTAssertFalse(store.inputEnabled) // rotation must not regrant
        store.session=DeskSession(target:"mac",name:"Mac",preferencesKey:"mac",kind:.desktop)
        store.consumeBridgeEvent(0,#"screens {"screens":[[0,"Mac"]],"mac":true,"hot_switch":true,"desktop_text_input":true}"#,Data())
        store.consumeBridgeEvent(0,"video 1 800 600",Data());store.session?.presented=1
        store.consumeBridgeEvent(0,#"status {"AndroidAccess":"view"}"#,Data())
        XCTAssertNil(store.session?.android);XCTAssertTrue(store.session?.hotSwitch==true)
        XCTAssertTrue(store.inputEnabled);XCTAssertTrue(store.clipboardAvailable)
    }

    @MainActor func testPreferenceMigrationAndResetSurviveReload()throws{
        let namespace="fun.gblg.gdesk.ios.tests.parity."+UUID().uuidString
        let d=try XCTUnwrap(UserDefaults(suiteName:namespace))
        defer{d.removePersistentDomain(forName:namespace)}
        // A profile created by R4, before transfer/monitor/color existed.
        d.set(Data(#"{"defaults":{"quality":"smooth","audio":true},"overrides":{"peer":{"direct":true}}}"#.utf8),forKey:"desk.preference.v1")
        let store=DeskStore(defaults:d)
        XCTAssertEqual(store.preferences.effective("peer").resolution,.quality)
        XCTAssertEqual(DeskPreference.standard.direct,true)
        store.persist(.init(quality:.ultra,audio:true,direct:false,resolution:.p2160,matchDisplay:true,color:.gray),device:nil)
        store.persist(.init(direct:true,resolution:.p768),device:"peer")
        let other=DeskStore(defaults:d)
        let profile=other.preferences.effective("peer")
        XCTAssertEqual(profile.quality,.ultra);XCTAssertEqual(profile.resolution,.p768)
        XCTAssertEqual(profile.matchDisplay,true);XCTAssertEqual(profile.color,.gray);XCTAssertEqual(profile.direct,true)
        other.persist(.init(),device:"peer")
        let restored=DeskStore(defaults:d)
        XCTAssertEqual(restored.preferences.effective("peer").resolution,.p2160)
        XCTAssertNil(restored.preferences.overrides["peer"])
        XCTAssertFalse(restored.preferences.effective("peer").direct ?? true)
        XCTAssertEqual(restored.connection,.idle)
    }
    #if DEBUG
    @MainActor func testLiveSessionPreferencesSurviveReloadWithoutPersistingHostStatus()throws{
        let namespace="fun.gblg.gdesk.ios.tests.session-preferences."+UUID().uuidString
        let d=try XCTUnwrap(UserDefaults(suiteName:namespace))
        defer{d.removePersistentDomain(forName:namespace)}
        let store=DeskStore(defaults:d)
        store.offlineCommand={_ in true}
        var s=DeskSession(target:"mac",name:"Mac",preferencesKey:"mac",kind:.desktop)
        s.controlReady=true;s.video=DeskVideoInfo("video 1 800 600");s.presented=1
        s.privacyAllowed=true;s.lockAllowed=true
        store.session=s
        XCTAssertTrue(store.inputEnabled)
        store.security(privacy:true)
        store.security(privacy:false)
        store.consumeBridgeEvent(0,#"status {"PrivacyScreen":{"allowed":true,"active":false,"pending":true}}"#,Data())
        store.consumeBridgeEvent(0,#"status {"PrivacyScreen":{"allowed":true,"active":false,"pending":false,"error":"unavailable"}}"#,Data())
        store.rememberKeyboard(.external)
        store.rememberFloatingKeyboard(true)
        store.setWatch(true)
        let reloaded=DeskStore(defaults:d)
        let mac=reloaded.preferences.effective("mac")
        XCTAssertEqual(mac.privacyScreen,true);XCTAssertEqual(mac.lockAfter,true)
        XCTAssertEqual(mac.keyboard,.external);XCTAssertEqual(mac.floatingKeyboard,true)
        XCTAssertEqual(mac.viewOnly,true);XCTAssertNil(reloaded.preferences.overrides["other"])
        XCTAssertEqual(reloaded.preferences.effective("other").privacyScreen,false)
        // Automatic reply and Android grant must never replace an explicit preference.
        store.session=DeskSession(target:"android",name:"Android",preferencesKey:"android",kind:.desktop)
        store.session?.android=DeskAndroidSessionAccess(.view)
        store.setWatch(true)
        XCTAssertNil(store.preferences.overrides["android"])
    }
    #endif

    @MainActor func testCatalogPersistenceScopeAndNativeLayouts()throws{
        let namespace="fun.gblg.gdesk.ios.tests.parity."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:namespace))
        defer{defaults.removePersistentDomain(forName:namespace)}
        let store=DeskStore(defaults:defaults)
        let peer=String(repeating:"a",count:64),appID=String(repeating:"b",count:64)
        // Offline protocol replies from synthetic test peers. No transport.start,
        // no login provider/browser, no connection to an actual remote device.
        store.consumeBridgeEvent(0,"account "+#"{"user":123,"providers":["github"]}"#,Data())
        let row:[String:Any]=["id":peer,"name":"示例电脑","role":"mac","machine":"machine-test","online":true,"controllerOnly":false]
        store.consumeBridgeEvent(0,"peers "+DeskWire.json([row])!,Data())
        let device=try XCTUnwrap(store.devices.first)
        XCTAssertEqual(device.host?.id,peer)
        let app=DeskCatalogEntry(id:appID,name:"示例应用",icon_png:nil)
        var catalog=DeskCatalogState(machine:device.id,target:peer,deviceName:device.name,user:123)
        catalog.loading=false;catalog.entries=[app,app]
        store.catalog=catalog

        // Host the actual shipping views with the parsed fixture, at iPhone and
        // iPad logical dimensions. Tests don't expose any synthetic user to app startup.
        for size in [CGSize(width:393,height:810),CGSize(width:820,height:1180)] {
            let details=UIHostingController(rootView:NavigationStack{DeviceDetails(deviceID:device.id)}.environmentObject(store))
            details.loadViewIfNeeded()
            details.view.frame=CGRect(origin:.zero,size:size)
            details.view.layoutIfNeeded()
            XCTAssertEqual(details.view.bounds.size,size)
            let grid=UIHostingController(rootView:CatalogPage().environmentObject(store))
            grid.loadViewIfNeeded()
            grid.view.frame=CGRect(origin:.zero,size:size);grid.view.layoutIfNeeded()
            XCTAssertEqual(grid.view.bounds.size,size)
        }
        store.addShortcuts([app.id],catalogID:catalog.id)
        XCTAssertEqual(store.shortcutsFor(device.id),[app]);XCTAssertNil(store.catalog)
        let reloaded=DeskStore(defaults:defaults)
        XCTAssertEqual(reloaded.shortcuts.entries(user:123,machine:device.id),[app])
        XCTAssertTrue(reloaded.shortcuts.entries(user:124,machine:device.id).isEmpty)
        store.consumeBridgeEvent(0,"account "+#"{"user":124,"providers":[]}"#,Data())
        XCTAssertTrue(store.shortcutsFor(device.id).isEmpty)
        XCTAssertNil(store.session);XCTAssertNil(store.toolSession)
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
    }
    @MainActor func testToolStartupReplayBinaryCoalescingAndDisconnect()throws{
        var commands=[String](),events=[DeskToolEvent]();var closed=false
        let wire=DeskToolSession(name:"fixture",machine:"machine-test",kind:.terminal,send:{commands.append($0);return true},hide:{},close:{closed=true})
        XCTAssertFalse(wire.send("pre-path"))
        wire.receive(DeskToolEvent("path direct",Data()))
        wire.receive(DeskToolEvent("termReady {}",Data()))
        wire.receive(DeskToolEvent("termTab {}",Data()))
        wire.receive(DeskToolEvent("termScreen 1",Data([1,2])))
        wire.receive(DeskToolEvent("termScreen 1",Data([3,4])))
        wire.attach {events.append($0)}
        XCTAssertEqual(events.map(\.name),["path","termReady","termTab","termScreen"])
        XCTAssertEqual(events.last?.data,Data([3,4]));XCTAssertEqual(events.last?.payload,"1")
        XCTAssertTrue(wire.send(#"{"op":"resize","tab_id":1,"rows":24,"cols":80}"#))
        XCTAssertEqual(commands.count,1)
        wire.receive(DeskToolEvent("termError one\ntwo  three",Data()))
        XCTAssertEqual(events.last?.payload,"one\ntwo  three")
        wire.disconnected("已断开");XCTAssertFalse(wire.connected);XCTAssertTrue(wire.ended)
        XCTAssertFalse(wire.send("stale"));wire.close();XCTAssertTrue(closed)
        wire.detach()
    }

    @MainActor func testAppQualitySelectionPersistsForNextSessionWithoutTouchingCurrentVideo()throws{
        let namespace="fun.gblg.gdesk.ios.tests.clarity."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:namespace))
        defer{defaults.removePersistentDomain(forName:namespace)}
        let store=DeskStore(defaults:defaults)
        var s=DeskSession(target:"fixture",name:"fixture",preferencesKey:"fixture",kind:.desktop)
        s.app=true;s.controlReady=true;s.presented=7;s.video=DeskVideoInfo("video 7 720 1392")
        store.session=s
        store.setQuality(.sharp);store.setResolution(.p1440)
        XCTAssertEqual(store.preferences.effective("fixture").quality,.sharp)
        XCTAssertEqual(store.preferences.effective("fixture").resolution,.p1440)
        XCTAssertEqual(store.session?.presented,7,"Existing app wire cannot live-update Mode; do not clear its current visible frame")
        XCTAssertEqual(store.session?.video?.codedW,720)
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
    }
    @MainActor func testAccountScopePermissionsAndNativePagesWithoutLiveCommands()throws{
        let namespace="fun.gblg.gdesk.ios.tests.account."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:namespace))
        defer{defaults.removePersistentDomain(forName:namespace)}
        let store=DeskStore(defaults:defaults)
        let id=String(repeating:"a",count:64)
        store.consumeBridgeEvent(0,"auditSupported",Data())
        store.consumeBridgeEvent(0,"feishuToggleSupported",Data())
        store.consumeBridgeEvent(0,"account "+#"{"user":321,"providers":["github"]}"#,Data())
        store.consumeBridgeEvent(0,"account-feishu "+#"{"user":321,"state":{"has_webhook":true,"enabled":false}}"#,Data())
        let row:[String:Any]=["id":id,"name":"测试设备","role":"svc","machine":"fixture","online":true,
            "permissions":["files":false,"terminal":true,"tcp":false]]
        store.consumeBridgeEvent(0,"peers "+DeskWire.json([row])!,Data())
        XCTAssertEqual(store.accountOps.feishu?.enabled,false)
        XCTAssertEqual(store.accountOps.feishu?.has_webhook,true)
        let host=try XCTUnwrap(store.devices.first?.host)
        XCTAssertFalse(host.allows(.files));XCTAssertTrue(host.allows(.terminal));XCTAssertFalse(host.allows(.ports))
        XCTAssertFalse(store.accountCanManage,"Offline fixtures must not authorize real account operations")
        XCTAssertFalse(store.changeNotification(user:321,enable:true))
        store.removeDevice(DeskRemoval(id:id,owner:321,name:"fixture",role:"service"))
        XCTAssertNil(store.removing)
        store.beginAccountDeletion(owner:321,provider:"github")
        XCTAssertNil(store.deletionOwner)
        // Mount actual shipping native pages with only offline synthetic account state.
        for size in [CGSize(width:393,height:810),CGSize(width:820,height:1180)]{
            let audit=UIHostingController(rootView:NavigationStack{AccountAuditPage()}.environmentObject(store))
            let devices=UIHostingController(rootView:NavigationStack{AccountDevicesPage()}.environmentObject(store))
            let about=UIHostingController(rootView:NavigationStack{AboutDeskPage()})
            for view in [audit.view!,devices.view!,about.view!] {
                view.frame=CGRect(origin:.zero,size:size);view.setNeedsLayout();view.layoutIfNeeded()
                XCTAssertEqual(view.bounds.size,size)
            }
        }
        store.consumeBridgeEvent(0,"account "+#"{"user":123,"providers":[]}"#,Data())
        XCTAssertNil(store.accountOps.feishu);XCTAssertNil(store.accountOps.records)
        store.consumeBridgeEvent(0,"account-feishu "+#"{"user":321,"state":{"has_webhook":true,"enabled":true}}"#,Data())
        XCTAssertNil(store.accountOps.feishu,"Late response for prior account must not leak state")
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
        XCTAssertNil(store.session);XCTAssertNil(store.toolSession)
    }
}
#endif
