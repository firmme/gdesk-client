#if canImport(UIKit) && canImport(XCTest)
import SwiftUI
import UIKit
import XCTest
@testable import GDesk

final class RotationTests:XCTestCase {
    @MainActor func testDirectionPolicyRequiresRealScene() {
        XCTAssertEqual(DeskInterfaceDirection(.portrait),.portrait)
        XCTAssertEqual(DeskInterfaceDirection(.portraitUpsideDown),.portrait)
        XCTAssertEqual(DeskInterfaceDirection(.landscapeLeft),.landscape)
        XCTAssertEqual(DeskInterfaceDirection(.landscapeRight),.landscape)
        XCTAssertNil(DeskInterfaceDirection(.unknown))
        let control=DeskSessionOrientation()
        XCTAssertFalse(control.canRotate)
        XCTAssertFalse(control.toggle())
        XCTAssertFalse(control.isRotating)
        XCTAssertNil(control.direction)
    }

    @MainActor func testFullSceneCanvasKeepsChromeInsetsSeparate(){
        let portrait=CGRect(x:0,y:0,width:402,height:874)
        let safe=UIEdgeInsets(top:62,left:0,bottom:34,right:0)
        let canvas=DeskSceneCanvas(bounds:portrait,insets:safe,scale:3)!
        XCTAssertEqual(canvas.size,portrait.size)
        XCTAssertEqual(canvas.chromeInsets,safe)
        let rotated=canvas.rotated(clockwise:true)!
        XCTAssertEqual(rotated.size,CGSize(width:874,height:402))
        XCTAssertEqual(rotated.chromeInsets,UIEdgeInsets(top:0,left:62,bottom:0,right:34))
        XCTAssertEqual(rotated.rotated(clockwise:false),canvas)
        XCTAssertFalse(rotated.matches(portrait.size))
        let viewport=DeskViewport(pointsW:Double(rotated.size.width),pointsH:Double(rotated.size.height),scale:Double(rotated.scale))!
        XCTAssertEqual(viewport.monitor,[2622,1206,300])
    }

    /// An actual UIKit window/scene in the disposable simulator, not a mock
    /// orientation. The fixture mounts the exact shipping button and anchor.
    /// No GDesk account, remote host or transport.start is involved.
    @MainActor func testActualSceneRotationAndViewport()async throws{
        #if targetEnvironment(simulator)
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap{$0 as? UIWindowScene}
            .first(where:{$0.activationState == .foregroundActive}))
        let original=try XCTUnwrap(scene.windows.first(where:{$0.isKeyWindow}))
        let initial=try XCTUnwrap(DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation))
        let control=DeskSessionOrientation()
        let measurement=RotationMeasurement()
        let window=UIWindow(windowScene:scene)
        window.frame=original.frame
        window.rootViewController=UIHostingController(rootView:RotationSurfaceFixture(control:control,measurement:measurement))
        window.makeKeyAndVisible()
        defer{window.isHidden=true;window.rootViewController=nil;original.makeKeyAndVisible()}
        await waitFor(2.5){control.direction != nil && measurement.viewport != nil}
        if UIDevice.current.userInterfaceIdiom == .pad{
            XCTAssertFalse(control.manualRotationAvailable)
            XCTAssertFalse(control.canRotate)
            XCTAssertFalse(control.toggle())
            XCTAssertNil(rotationButton(in:window))
            XCTAssertEqual(control.direction,initial)
            XCTAssertNotNil(measurement.viewport)
            return
        }
        await waitFor(2.5){control.canRotate && self.rotationButton(in:window)?.accessibilityLabel == control.actionTitle}
        let button=try XCTUnwrap(rotationButton(in:window))
        XCTAssertTrue(control.canRotate,"Shipping scene anchor must bind the real hosting window.")
        XCTAssertEqual(control.direction,initial)
        assertAvailable(button,window:window,title:"切换为"+initial.opposite.title)
        let initialViewport=try XCTUnwrap(measurement.viewport)
        let wanted=initial.opposite
        // Trigger the *actual production UIButton* target-action, not the controller.
        button.sendActions(for:.touchUpInside)
        XCTAssertEqual(measurement.activations,1)
        await waitFor(4){control.refresh();return !control.isRotating}
        XCTAssertFalse(control.isRotating,"Rotation request must time out or settle.")
        let actual=DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)
        if actual==wanted {
            XCTAssertEqual(control.direction,wanted)
            XCTAssertNil(control.failure)
            await waitFor(2.5){measurement.viewport.map{($0.widthPX>$0.heightPX)==(wanted == .landscape)} == true && measurement.viewport != initialViewport && button.isEnabled && button.accessibilityLabel==control.actionTitle}
            let updated=try XCTUnwrap(measurement.viewport)
            XCTAssertNotEqual(updated,initialViewport,"Actual stage layout must propagate its changed viewport.")
            if UIDevice.current.userInterfaceIdiom == .phone{
                XCTAssertEqual(updated.widthPX>updated.heightPX,wanted == .landscape)
            }
            print("ROTATION_RESULT actual UIKit button rotation confirmed: \(initial.title) → \(wanted.title); viewport \(initialViewport.widthPX)x\(initialViewport.heightPX) → \(updated.widthPX)x\(updated.heightPX)")
            assertAvailable(button,window:window,title:"切换为"+initial.title)
            button.sendActions(for:.touchUpInside)
            XCTAssertEqual(measurement.activations,2)
            await waitFor(4){control.refresh();return !control.isRotating}
            XCTAssertEqual(DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation),initial,
                "Tapping the exact same native rotation button again must return to the original direction.")
            await waitFor(2.5){measurement.viewport.map{($0.widthPX>$0.heightPX)==(initial == .landscape)} == true && measurement.viewport != updated && button.isEnabled && button.accessibilityLabel==control.actionTitle}
            let reverted=try XCTUnwrap(measurement.viewport)
            XCTAssertNotEqual(reverted,updated,"Second actual orientation change updates the visible stage too.")
            if UIDevice.current.userInterfaceIdiom == .phone{
                XCTAssertEqual(reverted.widthPX>reverted.heightPX,initial == .landscape)
            }
            XCTAssertNil(control.failure)
            print("ROTATION_RESULT actual UIKit button rotation confirmed: \(wanted.title) → \(initial.title); viewport \(updated.widthPX)x\(updated.heightPX) → \(reverted.widthPX)x\(reverted.heightPX)")
        }else{
            // Certain iPad windowing modes explicitly disallow programmatic
            // rotation. Report denial, not a successful physical direction change.
            XCTAssertNotNil(control.failure,"A UIKit denial must be visible and release the input gate.")
            XCTAssertEqual(control.direction,actual)
            await waitFor(1){button.isEnabled}
            assertAvailable(button,window:window,title:"切换为"+wanted.title)
            print("ROTATION_RESULT UIKit denied manual rotation; native button feedback and retry available; actual scene did not rotate")
            if UIDevice.current.userInterfaceIdiom == .phone{
                XCTFail("Full-screen iPhone simulator should support the requested orientation.")
            }else{
                control.clearFailure()
                button.sendActions(for:.touchUpInside)
                XCTAssertEqual(measurement.activations,2)
                await waitFor(4){control.refresh();return !control.isRotating}
                print("ROTATION_RESULT iPad native retry outcome: actual=\(control.direction?.title ?? "unknown"), error=\(control.failure != nil)")
            }
        }
        // If the OS allowed a delayed iPad retry, restore it via the same button.
        if DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation) != initial{
            await waitFor(1){button.isEnabled}
            button.sendActions(for:.touchUpInside)
            await waitFor(4){control.refresh();return !control.isRotating}
            XCTAssertEqual(DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation),initial)
        }
        #else
        throw XCTSkip("Simulator-only geometry exercise; do not rotate a user's physical device.")
        #endif
    }
    /// Exercise the shipping SessionScreen in a genuine simulator UIWindow;
    /// no account, coordinator, network or physical device is required.
    @MainActor func testFloatingSessionToolbarAutoFoldDragKeyboardRotateDisconnect()async throws{
        #if targetEnvironment(simulator)
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap{$0 as? UIWindowScene}
            .first{$0.activationState == .foregroundActive})
        let original=try XCTUnwrap(scene.windows.first{$0.isKeyWindow})
        let initial=try XCTUnwrap(DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation))
        let suite="GDesk.FloatingToolbar."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:suite))
        let input=GDeskInteractionController(),store=DeskStore(defaults:defaults)
        var session=DeskSession(target:"fixture",name:"测试",preferencesKey:"fixture",kind:.desktop)
        session.video=DeskVideoInfo("video 1 96 64 96 64")
        session.presented=1;session.controlReady=true;session.text=true
        store.session=session
        // Reuse the synthetic H.264 color test pattern, actually decoded
        // and drawn by shipping VideoToolbox/Metal. No user desktop data.
        let media=store.pipeline,fixtureHandle=UInt64.max
        media.begin(handle:fixtureHandle)
        media.receive(handle:fixtureHandle,generation:1,event:"video 1 96 64 96 64",payload:MediaVectors.wide[0])
        media.receive(handle:fixtureHandle,generation:1,event:"frame",payload:MediaVectors.wide[1])
        let priorIdle=UIApplication.shared.isIdleTimerDisabled
        let window=UIWindow(windowScene:scene)
        let host=UIHostingController(rootView:SessionScreen(input:input).environmentObject(store))
        window.rootViewController=host;window.makeKeyAndVisible()
        defer{
            media.end(handle:fixtureHandle)
            input.closeKeyboard();window.endEditing(true);window.isHidden=true;window.rootViewController=nil
            original.makeKeyAndVisible();UIApplication.shared.isIdleTimerDisabled=priorIdle
            defaults.removePersistentDomain(forName:suite)
        }
        func views(_ view:UIView)->[UIView]{[view]+view.subviews.flatMap(views)}
        func button(_ id:String)->DeskToolbarNativeButton?{
            views(host.view).compactMap{$0 as? DeskToolbarNativeButton}.first{
                $0.accessibilityIdentifier==id && $0.window===window && !$0.isHidden && $0.alpha>0.8 && $0.bounds.width>0
            }
        }
        func hit(_ view:UIView,at point:CGPoint?=nil)->Bool{
            let p=point ?? view.convert(CGPoint(x:view.bounds.midX,y:view.bounds.midY),to:window)
            guard let actual=window.hitTest(p,with:nil) else{return false}
            return actual===view || actual.isDescendant(of:view)
        }
        func bounds(_ view:UIView)->CGRect{view.convert(view.bounds,to:window)}
        func capture(_ name:String){
            window.layoutIfNeeded()
            let format=UIGraphicsImageRendererFormat();format.scale=scene.screen.scale
            let image=UIGraphicsImageRenderer(bounds:window.bounds,format:format).image{_ in
                window.drawHierarchy(in:window.bounds,afterScreenUpdates:true)
            }
            let attachment=XCTAttachment(image:image)
            attachment.name="Toolbar-"+name;attachment.lifetime = .keepAlways;add(attachment)
        }
        func checkConnection(){
            XCTAssertEqual(store.session?.id,session.id)
            XCTAssertTrue(store.inputEnabled)
        }
        let start=Date()
        await waitFor(3){input.engine.enabled && button("session.toolbar.collapse") != nil && button("session.disconnect") != nil &&
            media.displayReady(handle:fixtureHandle,generation:1) != nil}
        XCTAssertNotNil(media.displayReady(handle:fixtureHandle,generation:1),"Synthetic QA screen must really be drawn")
        XCTAssertTrue(input.engine.enabled)
        let stageView=try XCTUnwrap(views(host.view).first{$0 is GDeskInputView})
        let stage=bounds(stageView)
        XCTAssertEqual(stage.width,window.bounds.width,accuracy:1)
        XCTAssertEqual(stage.height,window.bounds.height,accuracy:1)
        let safeStage=window.bounds.inset(by:window.safeAreaInsets)
        let before=try XCTUnwrap(store.currentViewport)
        let fold=try XCTUnwrap(button("session.toolbar.collapse"))
        let disconnect=try XCTUnwrap(button("session.disconnect"))
        XCTAssertTrue(hit(fold));XCTAssertTrue(hit(disconnect))
        XCTAssertLessThanOrEqual(bounds(fold).maxX,safeStage.maxX+1,"Expanded toolbar must stay within the usable chrome area")
        XCTAssertTrue(hit(stageView,at:CGPoint(x:stage.maxX-6,y:stage.midY)),"Outside chrome must still route to remote input")
        capture("Expanded")
        // Real 5s shipping timeout. Use a short grace period for the UI animation.
        await waitFor(6.5){button("session.toolbar.expand").map{hit($0)}==true && button("session.disconnect")==nil}
        let handle=try XCTUnwrap(button("session.toolbar.expand"))
        XCTAssertGreaterThanOrEqual(Date().timeIntervalSince(start),4.7)
        XCTAssertNil(button("session.disconnect"));XCTAssertTrue(hit(handle))
        XCTAssertLessThanOrEqual(bounds(handle).width,37)
        XCTAssertLessThan(abs(bounds(handle).minX-safeStage.minX),2)
        XCTAssertTrue(hit(stageView,at:CGPoint(x:stage.midX,y:stage.midY)),"Collapsed chrome must not intercept the screen")
        print("TOOLBAR_AUTO_FOLD elapsed=\(Date().timeIntervalSince(start)) frame=\(bounds(handle))")
        capture("Collapsed-Left")
        // The actual production UIPanGestureRecognizer is attached. Drive
        // its same handler phases for deterministic in-process UIKit tests.
        XCTAssertTrue(handle.gestureRecognizers?.contains{$0 is UIPanGestureRecognizer}==true)
        let translation=CGSize(width:stage.width,height:stage.height*0.73)
        handle.applyPan(.zero,phase:.began)
        handle.applyPan(translation,phase:.changed)
        handle.sendActions(for:.touchUpInside)
        XCTAssertTrue(handle.dragging)
        handle.applyPan(translation,phase:.ended)
        await waitFor(2){button("session.toolbar.expand").map{abs(bounds($0).maxX-safeStage.maxX)<2 && bounds($0).minY>stage.midY}==true}
        let right=try XCTUnwrap(button("session.toolbar.expand"))
        XCTAssertLessThan(abs(bounds(right).maxX-safeStage.maxX),2)
        XCTAssertGreaterThan(bounds(right).minY,stage.midY)
        XCTAssertTrue(hit(right));XCTAssertNil(button("session.disconnect"),"Drag completion must not activate the tap action")
        print("TOOLBAR_DRAG snapped right frame=\(bounds(right))")
        capture("Dragged-Right")
        right.sendActions(for:.touchUpInside)
        await waitFor(2){button("session.toolbar.collapse").map{hit($0)}==true && button("session.disconnect") != nil && button("session.toolbar.expand")==nil}
        XCTAssertNil(button("session.toolbar.expand"))
        checkConnection();XCTAssertEqual(store.currentViewport,before)
        // Keep the menu's real state and keyboard active beyond 5 seconds;
        // the toolbar must not vanish while the controls are being used.
        input.openMenu()
        try await Task.sleep(for:.seconds(5.25))
        XCTAssertNotNil(button("session.toolbar.collapse"),"Keyboard selection must suspend the fold timer")
        input.floating=false;input.choose(.computer)
        await waitFor(2){input.engine.camera.bottomOcclusion>20 && views(host.view).contains{($0 as? UIButton)?.currentTitle=="A"}}
        XCTAssertGreaterThan(input.engine.camera.bottomOcclusion,20)
        try await Task.sleep(for:.seconds(5.25))
        let dockedFold=try XCTUnwrap(button("session.toolbar.collapse"))
        XCTAssertNotNil(button("session.disconnect"),"Docked keyboard remains operable after timeout")
        XCTAssertLessThanOrEqual(bounds(dockedFold).maxY,stage.minY+input.engine.camera.visibleBottom+1.5)
        XCTAssertTrue(input.showing);XCTAssertEqual(store.currentViewport,before)
        dockedFold.sendActions(for:.touchUpInside)
        await waitFor(2){button("session.toolbar.expand").map{hit($0)}==true}
        let dockedHandle=try XCTUnwrap(button("session.toolbar.expand"))
        XCTAssertLessThanOrEqual(bounds(dockedHandle).maxY,stage.minY+input.engine.camera.visibleBottom+1.5)
        XCTAssertTrue(input.showing,"Manually folding chrome must not dismiss or restart the keyboard")
        input.closeKeyboard()
        await waitFor(2){input.engine.camera.bottomOcclusion==0}
        dockedHandle.sendActions(for:.touchUpInside)
        if UIDevice.current.userInterfaceIdiom == .pad {
            await waitFor(2){button("session.disconnect") != nil}
            XCTAssertNil(rotationButton(in:window),"iPad must hide the manual rotate control")
            XCTAssertEqual(store.currentViewport,before)
        }else{
            await waitFor(2){self.rotationButton(in:window)?.isEnabled==true && button("session.disconnect") != nil}
            let rotate=try XCTUnwrap(rotationButton(in:window))
            XCTAssertTrue(hit(rotate));rotate.sendActions(for:.touchUpInside)
            await waitFor(4){
                DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)==initial.opposite && store.currentViewport != before
            }
            let rotated=DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)==initial.opposite
            if rotated{
                let rotatedStage=bounds(stageView)
                let rotatedSafeStage=window.bounds.inset(by:window.safeAreaInsets)
                XCTAssertEqual(rotatedStage.width,window.bounds.width,accuracy:1)
                XCTAssertEqual(rotatedStage.height,window.bounds.height,accuracy:1)
                let viewport=try XCTUnwrap(store.currentViewport)
                XCTAssertEqual(viewport.widthPX,Int((window.bounds.width*scene.screen.scale).rounded()))
                XCTAssertEqual(viewport.heightPX,Int((window.bounds.height*scene.screen.scale).rounded()))
                let currentFold=try XCTUnwrap(button("session.toolbar.collapse"))
                currentFold.sendActions(for:.touchUpInside)
                await waitFor(2){button("session.toolbar.expand").map{hit($0)}==true}
                let currentHandle=try XCTUnwrap(button("session.toolbar.expand"))
                XCTAssertLessThan(abs(bounds(currentHandle).maxX-rotatedSafeStage.maxX),2)
                XCTAssertTrue(rotatedStage.insetBy(dx:-2,dy:-2).contains(bounds(currentHandle)))
                currentHandle.sendActions(for:.touchUpInside)
                await waitFor(2){self.rotationButton(in:window)?.isEnabled==true}
                let reverse=try XCTUnwrap(rotationButton(in:window))
                reverse.sendActions(for:.touchUpInside)
                await waitFor(4){DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)==initial && store.currentViewport==before}
                XCTAssertEqual(DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation),initial)
                XCTAssertEqual(store.currentViewport,before)
                print("TOOLBAR_ROTATION both geometry transitions verified")
            }else{
                XCTFail("iPhone real scene should rotate")
            }
        }
        checkConnection()
        if let handle=button("session.toolbar.expand"){
            handle.sendActions(for:.touchUpInside);await waitFor(2){button("session.disconnect") != nil}
        }
        await waitFor(2){button("session.disconnect").map{hit($0)}==true}
        let end=try XCTUnwrap(button("session.disconnect"))
        XCTAssertTrue(hit(end),"The actual disconnect button must be hittable after scene geometry has settled");end.sendActions(for:.touchUpInside)
        await waitFor(2){store.session==nil}
        XCTAssertNil(store.session);XCTAssertFalse(store.inputEnabled)
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
        print("TOOLBAR_DISCONNECT actual native target action ended session")
        #else
        throw XCTSkip("Simulator-only toolbar test")
        #endif
    }

    @MainActor private func rotationButton(in view:UIView)->DeskRotateNativeButton?{
        if let button=view as? DeskRotateNativeButton,button.accessibilityIdentifier=="session.rotate"{return button}
        for child in view.subviews{if let button=rotationButton(in:child){return button}}
        return nil
    }
    @MainActor private func assertAvailable(_ button:DeskRotateNativeButton,window:UIWindow,title:String,
        file:StaticString=#filePath,line:UInt=#line){
        XCTAssertTrue(button.window===window,file:file,line:line)
        XCTAssertTrue(button.isEnabled && button.isUserInteractionEnabled && !button.isHidden && button.alpha>0,file:file,line:line)
        XCTAssertGreaterThanOrEqual(button.bounds.width,43,file:file,line:line)
        XCTAssertGreaterThanOrEqual(button.bounds.height,43,file:file,line:line)
        XCTAssertTrue(button.isAccessibilityElement,file:file,line:line)
        XCTAssertEqual(button.accessibilityLabel,title,file:file,line:line)
        let rect=button.convert(button.bounds,to:window)
        XCTAssertTrue(window.bounds.intersects(rect),file:file,line:line)
    }
    @MainActor private func waitFor(_ seconds:Double,_ predicate:()->Bool)async{
        let deadline=Date().addingTimeInterval(seconds)
        while !predicate(),Date()<deadline {
            try? await Task.sleep(nanoseconds:40_000_000)
        }
    }
}
@MainActor private final class RotationMeasurement {
    var viewport:DeskViewport?
    var activations=0
    func record(_ size:CGSize,scale:CGFloat){
        viewport=DeskViewport(pointsW:Double(size.width),pointsH:Double(size.height),scale:Double(scale))
    }
}
private struct RotationSurfaceFixture:View{
    @ObservedObject var control:DeskSessionOrientation
    let measurement:RotationMeasurement
    @Environment(\.displayScale) private var scale
    var body:some View{
        GeometryReader{geo in
            VStack{if control.manualRotationAvailable{DeskRotateButton(orientation:control,beforeRotation:{measurement.activations+=1})};Spacer()}
                .frame(maxWidth:.infinity,maxHeight:.infinity)
                .background{DeskOrientationAnchor(orientation:control).allowsHitTesting(false)}
                .onAppear{if let canvas=control.canvas{measurement.record(canvas.size,scale:canvas.scale)}}
                .onChange(of:control.canvas){_,canvas in if let canvas{measurement.record(canvas.size,scale:canvas.scale)}}
                .onChange(of:geo.size){_,_ in control.refresh()}
        }.ignoresSafeArea(.keyboard)
    }
}
#endif
