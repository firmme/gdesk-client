import UIKit
import XCTest

/// Run on a disposable unpaired simulator, not an existing account or an actual host.
/// These tests intentionally do not press "Connect" or open an external sign-in URL.
final class ControllerSmokeTests: XCTestCase {
    private func element(_ id: String, _ app: XCUIApplication) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: id).firstMatch
    }

    func testCleanInstallAndOfflineNavigation() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launch()
        XCTAssertEqual(app.state, .runningForeground)
        XCTAssertTrue(element("app.home", app).waitForExistence(timeout: 8), "Home must not depend on an account or network")
        let settings = element("nav.settings", app)
        XCTAssertTrue(settings.waitForExistence(timeout: 4))
        settings.tap()
        XCTAssertTrue(element("settings.screen", app).waitForExistence(timeout: 4))
        let account = element("nav.account", app)
        XCTAssertTrue(account.waitForExistence(timeout: 4))
        account.tap()
        XCTAssertTrue(element("account.screen", app).waitForExistence(timeout: 4))
        XCTAssertTrue(element("account.connect", app).exists)
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "Offline account – explicit connect"
        shot.lifetime = .keepAlways
        add(shot)
    }

    func testOfflineRotationKeepsNavigationReachable() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launch()
        let device = XCUIDevice.shared
        defer { device.orientation = .portrait }
        for orientation in [UIDeviceOrientation.landscapeLeft, .portrait] {
            device.orientation = orientation
            let identified = element("nav.settings", app)
            var settings = identified
            if !identified.waitForExistence(timeout:2) || !identified.isHittable {
                // UIKit's compact landscape tab bar preserves the native "设置"
                // button and label but can omit the SwiftUI tab item's custom ID.
                let nativeTab=app.tabBars.buttons["设置"]
                if nativeTab.waitForExistence(timeout:2),nativeTab.isHittable {
                    settings=nativeTab
                }else{
                    // Regular-width navigation may legitimately collapse the
                    // sidebar. Use its exact native action, not a generic button.
                    let sidebar=app.navigationBars.buttons["显示边栏"]
                    if sidebar.waitForExistence(timeout:2),sidebar.isHittable{sidebar.tap()}
                }
            }
            XCTAssertTrue(settings.waitForExistence(timeout:5),"Settings entry missing after "+String(describing:orientation))
            XCTAssertTrue(settings.isHittable, "Settings entry blocked after rotation")
            settings.tap()
            XCTAssertTrue(element("settings.screen",app).waitForExistence(timeout:5),"Must actually reach settings after rotating")
        }
        // This is an offline layout check. It does not satisfy a remote-session rotation test.
    }

    func testNativeDisplayPreferences() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launch()
        let settings = element("nav.settings",app)
        XCTAssertTrue(settings.waitForExistence(timeout:6));settings.tap()
        let resolution=element("preference.resolution",app)
        XCTAssertTrue(resolution.waitForExistence(timeout:5))
        XCTAssertTrue(element("preference.matchDisplay",app).exists)
        XCTAssertTrue(element("preference.color",app).exists)
        resolution.tap()
        let fourK=app.descendants(matching:.any).matching(NSPredicate(format:"label == %@", "4K（2160p）")).firstMatch
        XCTAssertTrue(fourK.waitForExistence(timeout:4))
        fourK.tap()
        XCTAssertTrue(resolution.waitForExistence(timeout:4))
        let shot=XCTAttachment(screenshot:app.screenshot())
        shot.name="Native transfer resolution and remote system display controls"
        shot.lifetime = .keepAlways; add(shot)
        resolution.tap()
        let reset=app.descendants(matching:.any).matching(NSPredicate(format:"label == %@", "跟随画质（默认）")).firstMatch
        XCTAssertTrue(reset.waitForExistence(timeout:4));reset.tap()
    }

    func testOfflineAccountManagementAndAboutNavigation()throws{
        continueAfterFailure=false
        let app=XCUIApplication();app.launch()
        let account=element("nav.account",app)
        XCTAssertTrue(account.waitForExistence(timeout:6));account.tap()
        let audit=element("account.audit",app)
        XCTAssertTrue(audit.waitForExistence(timeout:5));audit.tap()
        XCTAssertTrue(element("audit.screen",app).waitForExistence(timeout:5))
        // iPad's sidebar toggle is also a navigation-bar button. The native
        // BackButton in the active detail bar is the actual pop action.
        let auditBack=app.navigationBars["连接日志与通知"].buttons["BackButton"]
        XCTAssertTrue(auditBack.waitForExistence(timeout:5))
        XCTAssertTrue(auditBack.isHittable);auditBack.tap()
        let devices=element("account.devices",app)
        XCTAssertTrue(devices.waitForExistence(timeout:5));devices.tap()
        XCTAssertTrue(element("devices.manage",app).waitForExistence(timeout:5))
        let devicesBack=app.navigationBars["管理设备"].buttons["BackButton"]
        XCTAssertTrue(devicesBack.waitForExistence(timeout:5))
        XCTAssertTrue(devicesBack.isHittable);devicesBack.tap()
        let about=element("about.entry",app)
        if !about.isHittable {app.swipeUp()}
        XCTAssertTrue(about.waitForExistence(timeout:5));about.tap()
        XCTAssertTrue(element("about.screen",app).waitForExistence(timeout:5))
        XCTAssertTrue(element("about.check",app).exists)
        // Do not press the update check (network), connect (real account), or a destructive action.
        let shot=XCTAttachment(screenshot:app.screenshot())
        shot.name="Native iOS version and distribution guidance";shot.lifetime = .keepAlways;add(shot)
    }
}
