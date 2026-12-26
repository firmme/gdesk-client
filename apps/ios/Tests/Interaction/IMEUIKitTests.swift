#if canImport(UIKit) && canImport(XCTest)
import UIKit
import SwiftUI
import XCTest
@testable import GDesk

// Compose the real remote interaction layer and accessories in precisely the
// stack/layout used by SessionScreen. There is no network/session/identity in
// this fixture, and it exists only in the unit-test bundle.
private struct InteractionViewportFixture:View {
    @ObservedObject var controller:GDeskInteractionController
    var body:some View {
        GeometryReader { _ in
            ZStack(alignment:.bottom) {
                Color.black
                GDeskInteractionSurface(controller:controller,
                    videoPixels:CGSize(width:1920,height:1080),hostIsMac:false,
                    enabled:true,singleApp:false,epoch:0,textInput:true,send:{_ in})
                GDeskInteractionAccessories(controller:controller)
            }.clipped()
        }.ignoresSafeArea(.keyboard)
    }
}

// These are iOS target tests (real UIKit editing operations). They complement the
// pure command/gesture tests and do not substitute for a real Chinese keyboard.
@MainActor final class IMEUIKitTests:XCTestCase {
    private func editing()->(GDeskIMEView,UIWindow) {
        let w:UIWindow
        if let scene=UIApplication.shared.connectedScenes.compactMap({$0 as? UIWindowScene}).first {
            w=UIWindow(windowScene:scene)
        } else { w=UIWindow(frame:CGRect(x:0,y:0,width:320,height:480)) }
        let host=UIViewController(), view=GDeskIMEView()
        w.rootViewController=host;w.makeKeyAndVisible();view.frame=CGRect(x:0,y:0,width:1,height:1)
        host.view.addSubview(view);view.beginDraft();_ = view.becomeFirstResponder()
        return (view,w)
    }
    private func settle() async {
        await withCheckedContinuation { c in DispatchQueue.main.async { c.resume() } }
    }
    func testCandidateThenUnmarkDeliversExactlyOnce() async {
        let (v,w)=editing();defer {w.isHidden=true}
        var texts=[String]();v.onText={texts.append($0)}
        v.setMarkedText("ni",selectedRange:NSRange(location:2,length:0))
        v.setMarkedText("nihao",selectedRange:NSRange(location:5,length:0));await settle()
        XCTAssertTrue(texts.isEmpty,"Preedit must stay local")
        v.setMarkedText("你好",selectedRange:NSRange(location:2,length:0))
        v.unmarkText();await settle();await settle()
        XCTAssertEqual(texts,["你好"])
        // Two intentional identical submissions are two inputs, not duplicates.
        v.insertText("你好");await settle();XCTAssertEqual(texts,["你好","你好"])
    }
    func testReplacingCompositionWithCommittedCandidate() async {
        let (v,w)=editing();defer {w.isHidden=true}
        var texts=[String]();v.onText={texts.append($0)}
        v.setMarkedText("zhong",selectedRange:NSRange(location:5,length:0));await settle()
        v.insertText("中");await settle()
        XCTAssertEqual(texts,["中"])
        XCTAssertEqual(v.text ?? "","")
    }
    func testLocalCancelAndBackspaceAreNotRemoteText() async {
        let (v,w)=editing();defer {w.isHidden=true}
        var texts=[String](), backs=0;v.onText={texts.append($0)};v.onBackspace={backs+=1}
        v.setMarkedText("abc",selectedRange:NSRange(location:3,length:0));v.deleteBackward()
        XCTAssertEqual(backs,0)
        v.clearDraft();await settle();XCTAssertTrue(texts.isEmpty)
        v.deleteBackward();XCTAssertEqual(backs,1)
        v.setMarkedText("未提交",selectedRange:NSRange(location:3,length:0))
        _=v.resignFirstResponder();await settle()
        XCTAssertTrue(texts.isEmpty,"Dismissing or backgrounding must not commit stale text")
    }
    func testDoubleTapOpensMenuWithoutTogglingKeyboardTwice() async throws {
        let c=GDeskInteractionController()
        c.engine.route(enabled:true,mac:true,singleApp:false,epoch:0,text:true)
        c.toolbarTap();try await Task.sleep(nanoseconds:360_000_000)
        XCTAssertTrue(c.showing);XCTAssertFalse(c.choosing)
        c.toolbarTap();c.toolbarTap();try await Task.sleep(nanoseconds:340_000_000)
        XCTAssertTrue(c.choosing);XCTAssertTrue(c.showing)
        c.choose(.computer);c.toggleModifier(17);c.page=1;c.page=0
        XCTAssertEqual(c.modifiers,[17]);c.closeKeyboard();XCTAssertTrue(c.modifiers.isEmpty)
    }
    func testIMEVisibilityDoesNotRenegotiateOrResetVideoGeometry() {
        let c=GDeskInteractionController()
        c.engine.route(enabled:true,mac:false,singleApp:false,epoch:0,text:true)
        c.engine.geometry(stage:CGSize(width:393,height:780),source:CGSize(width:1920,height:1080))
        let frame=c.engine.camera.rect
        c.choose(.system);XCTAssertEqual(c.engine.camera.rect,frame)
        c.closeKeyboard();XCTAssertEqual(c.engine.camera.rect,frame)
    }

    private func views(_ v:UIView)->[UIView] { [v]+v.subviews.flatMap(views) }
    private func eventually(_ predicate: @MainActor ()->Bool) async -> Bool {
        for _ in 0..<40 {
            if predicate() { return true }
            try? await Task.sleep(nanoseconds:100_000_000)
        }
        return predicate()
    }
    private func sameRect(_ a:CGRect,_ b:CGRect)->Bool {
        abs(a.minX-b.minX)<1 && abs(a.minY-b.minY)<1 &&
            abs(a.width-b.width)<1 && abs(a.height-b.height)<1
    }
    func testExplicitSystemKeyboardRecoversAfterTransientResponder() async throws {
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes
            .compactMap{$0 as? UIWindowScene}.first{$0.activationState == .foregroundActive})
        let previous=scene.windows.first(where:{$0.isKeyWindow})
        let c=GDeskInteractionController()
        let host=UIHostingController(rootView:InteractionViewportFixture(controller:c))
        let w=UIWindow(windowScene:scene)
        w.rootViewController=host;w.makeKeyAndVisible()
        defer{c.closeKeyboard();w.endEditing(true);w.isHidden=true;previous?.makeKey()}
        let ready=await eventually{c.engine.enabled}
        XCTAssertTrue(ready)
        let ime=try XCTUnwrap(views(host.view).compactMap{$0 as? GDeskIMEView}.first)
        let temporary=UITextField(frame:CGRect(x:10,y:10,width:90,height:28))
        host.view.addSubview(temporary)
        XCTAssertTrue(temporary.becomeFirstResponder())
        c.choose(.system)
        XCTAssertFalse(ime.isFirstResponder,"Do not steal a real active text entry")
        _=temporary.resignFirstResponder();temporary.removeFromSuperview()
        let focused=await eventually{ime.isFirstResponder}
        XCTAssertTrue(focused,"Explicit keyboard choice survives a menu/focus transition")
        let surface=try XCTUnwrap(views(host.view).compactMap{$0 as? GDeskInputView}.first)
        for _ in 0..<12{
            surface.route(source:CGSize(width:1920,height:1080),mac:false,enabled:false,singleApp:false,epoch:0,text:true,keyboardAllowed:true,send:{_ in})
            XCTAssertTrue(ime.isFirstResponder,"Transient drawable mismatch must not resign IME")
            surface.route(source:CGSize(width:1920,height:1080),mac:false,enabled:true,singleApp:false,epoch:0,text:true,keyboardAllowed:true,send:{_ in})
        }
        c.closeKeyboard()
        try await Task.sleep(for:.seconds(1))
        XCTAssertFalse(ime.isFirstResponder,"Delayed focus retry must not reopen a closed keyboard")
    }
    func testHostedInteractionViewportAndKeyboardHitRouting() async throws {
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes
            .compactMap{$0 as? UIWindowScene}.first{$0.activationState == .foregroundActive})
        let previous=scene.windows.first(where:{$0.isKeyWindow})
        let c=GDeskInteractionController()
        let h=UIHostingController(rootView:InteractionViewportFixture(controller:c))
        let w=UIWindow(windowScene:scene)
        w.rootViewController=h;w.makeKeyAndVisible()
        defer {
            c.closeKeyboard();w.endEditing(true);w.isHidden=true;previous?.makeKey()
        }
        let available = await eventually {
            h.view.layoutIfNeeded()
            return c.engine.enabled && self.views(h.view).contains{$0 is GDeskInputView} &&
                c.engine.camera.rect.width>0
        }
        XCTAssertTrue(available,"The actual GDeskInteractionSurface must be installed and ready")
        let surface=try XCTUnwrap(views(h.view).first{$0 is GDeskInputView})
        let ime=try XCTUnwrap(views(surface).first{$0 is GDeskIMEView} as? GDeskIMEView)
        // Use actual coordinates in the hosting hierarchy, not arbitrary pretend
        // rectangles. The free point is near the top even on landscape iPads.
        let free=surface.convert(CGPoint(x:surface.bounds.midX,y:surface.bounds.height*0.12),to:w)
        let base=surface.convert(surface.bounds,to:w)
        let video=c.engine.camera.rect
        let baseViewport=c.engine.camera.stage
        func hits(_ v:UIView,_ p:CGPoint)->Bool {
            guard let hit=w.hitTest(p,with:nil) else { return false }
            return hit===v || hit.isDescendant(of:v)
        }
        func assertViewport(_ state:String,unchanged:Bool=true,file:StaticString=#filePath,line:UInt=#line) {
            h.view.layoutIfNeeded()
            XCTAssertTrue(self.sameRect(base,surface.convert(surface.bounds,to:w)),"Stage moved during "+state,file:file,line:line)
            if unchanged{XCTAssertTrue(self.sameRect(video,c.engine.camera.rect),"Video moved during "+state,file:file,line:line)}
            XCTAssertEqual(baseViewport,c.engine.camera.stage,"Viewport would be renegotiated during "+state,file:file,line:line)
        }
        XCTAssertTrue(hits(surface,free),"Closed keyboard must not steal video touches")

        c.floating=true;c.choose(.computer)
        let keyboardAppeared = await eventually {
            h.view.layoutIfNeeded()
            return self.views(h.view).contains { ($0 as? UIButton)?.currentTitle == "A" && $0.window != nil && $0.bounds.width>0 }
        }
        XCTAssertTrue(keyboardAppeared,"The real floating keyboard (including UIKit key A) must render")
        let letter=try XCTUnwrap(views(h.view).first{($0 as? UIButton)?.currentTitle=="A"} as? UIButton)
        let keyPoint=letter.convert(CGPoint(x:letter.bounds.midX,y:letter.bounds.midY),to:w)
        assertViewport("floating keyboard")
        XCTAssertTrue(hits(surface,free),"Floating keyboard must not intercept touches outside its own bounds")
        XCTAssertTrue(hits(letter,keyPoint),"Touching a real rendered keyboard key must reach that key")
        c.closeKeyboard()
        let cleared=await eventually{self.hitsSurfaceAfterLayout(h,w,surface,free) && !self.views(h.view).contains{$0===letter}}
        XCTAssertTrue(cleared,"After retraction the stage must receive touches")
        assertViewport("retracted floating keyboard")

        c.choose(.system)
        let focused=await eventually{ime.isFirstResponder}
        XCTAssertTrue(focused,"Opening system input must activate the actual UIKit IME responder")
        // The actual native responder may show a docked, floating or hardware
        // keyboard. A docked software keyboard has a measured bottom overlap.
        try await Task.sleep(nanoseconds:650_000_000)
        let systemOcclusion=c.engine.camera.bottomOcclusion
        assertViewport("native IME",unchanged:systemOcclusion==0)
        if systemOcclusion>20{
            let visible=c.engine.camera.visibleBottom
            if video.maxY<=visible+0.5{XCTAssertEqual(c.engine.camera.rect.minY,video.minY,accuracy:0.5)}
            else{XCTAssertLessThan(c.engine.camera.rect.minY,video.minY)}
            XCTAssertLessThanOrEqual(c.engine.camera.rect.maxY,visible+0.5)
            XCTAssertEqual(c.engine.camera.rect.width,video.width,accuracy:0.5)
            XCTAssertEqual(c.engine.camera.rect.height,video.height,accuracy:0.5)
            XCTAssertEqual(c.engine.camera.rect.width/c.engine.camera.rect.height,1920.0/1080,accuracy:0.0001)
            print("NATIVE_IME_DOCKED occlusion=\(systemOcclusion) rect=\(c.engine.camera.rect)")
        }else{
            print("NATIVE_IME_NO_DOCKED_FRAME (hardware/floating keyboard)")
        }
        XCTAssertTrue(hits(surface,free),"Native IME must not capture touches outside keyboard")
        c.closeKeyboard()
        let dismissed=await eventually{!ime.isFirstResponder && !c.showing}
        XCTAssertTrue(dismissed,"Closing system input must retract focus")
        try await Task.sleep(nanoseconds:350_000_000)
        assertViewport("retracted native IME")
        XCTAssertTrue(hits(surface,free))
    }
    func testHostedDefaultFitAndPointerFollowWithActualDockedKeyboard() async throws {
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes
            .compactMap{$0 as? UIWindowScene}.first{$0.activationState == .foregroundActive})
        let previous=scene.windows.first(where:{$0.isKeyWindow})
        let c=GDeskInteractionController()
        let host=UIHostingController(rootView:InteractionViewportFixture(controller:c))
        let window=UIWindow(windowScene:scene)
        window.rootViewController=host;window.makeKeyAndVisible()
        defer{
            c.closeKeyboard();window.endEditing(true);window.isHidden=true;previous?.makeKey()
        }
        let ready=await eventually{
            host.view.layoutIfNeeded()
            return c.engine.enabled && c.cameraPresentation.stage.width>0 &&
                c.cameraPresentation==c.engine.camera.presentation
        }
        XCTAssertTrue(ready)
        let stage=c.cameraPresentation.stage
        let full=c.cameraPresentation.rect
        XCTAssertEqual(c.canvasLayout,.fit)
        XCTAssertLessThanOrEqual(full.width,stage.width+1)
        XCTAssertLessThanOrEqual(full.height,stage.height+1)
        XCTAssertEqual(c.engine.camera.zoom,1)
        XCTAssertEqual(full.width/full.height,1920.0/1080,accuracy:0.0001)
        c.floating=false;c.choose(.computer)
        let actualKeyboard=await eventually {
            host.view.layoutIfNeeded()
            return c.engine.camera.bottomOcclusion>20 && self.views(host.view).contains{
                ($0 as? UIButton)?.currentTitle=="A" && $0.window===window && $0.bounds.width>0
            }
        }
        XCTAssertTrue(actualKeyboard,"Measured docked keyboard is a real rendered overlay")
        XCTAssertEqual(c.engine.camera.stage,stage,"The keyboard must not resize the host viewport")
        let visible=c.engine.camera.visibleBottom
        XCTAssertLessThan(visible,stage.height)
        if full.maxY<=visible+0.5{XCTAssertEqual(c.engine.camera.rect.minY,full.minY,accuracy:0.5,"No overlap: no unnecessary picture movement")}
        else{XCTAssertLessThan(c.engine.camera.rect.minY,full.minY,"Docked keyboard moves only overlapping picture")}
        XCTAssertEqual(c.engine.camera.rect.width,full.width,accuracy:0.5)
        XCTAssertEqual(c.engine.camera.rect.height,full.height,accuracy:0.5)
        XCTAssertLessThanOrEqual(c.engine.camera.rect.maxY,visible+0.5)
        XCTAssertEqual(c.engine.camera.rect.width/c.engine.camera.rect.height,1920.0/1080,accuracy:0.0001)
        print("DOCKED_KEYBOARD stage=\(stage) before=\(full) after=\(c.engine.camera.rect) visible=\(visible)")
        // Explicit cover still follows target edges while the keyboard is docked.
        c.setCanvasLayout(.fillHeight)
        // Exercise the shipping relative input engine with swipes inside the
        // still-visible portion, not under the actual docked keyboard.
        for i in 0..<8{
            let a=CGPoint(x:stage.width/2,y:visible*0.1),b=CGPoint(x:stage.width/2,y:visible*0.83)
            let t=Double(i)+1
            c.engine.touchDown([1:a],at:t)
            c.engine.touchMove([1:b],at:t+0.1)
            c.engine.touchUp([1:b],at:t+0.12);c.engine.tick(at:t+0.15)
        }
        XCTAssertEqual(c.engine.cursor.y,1,accuracy:0.001)
        let projected=c.engine.camera.projected(c.engine.cursor)
        XCTAssertLessThanOrEqual(projected.y,visible+0.5,"Virtual mouse and its drawn image must follow into the non-covered area")
        XCTAssertEqual(c.engine.camera.stage,stage)
        let mapped=await eventually{c.cameraPresentation==c.engine.camera.presentation}
        XCTAssertTrue(mapped,"Native render and input geometry are published as the same atomic rect")
        c.closeKeyboard()
        c.setCanvasLayout(.fit)
        let retracted=await eventually{
            host.view.layoutIfNeeded()
            return c.engine.camera.bottomOcclusion==0 && !c.showing
        }
        XCTAssertTrue(retracted)
        XCTAssertEqual(c.engine.camera.stage,stage)
        XCTAssertTrue(sameRect(full,c.engine.camera.rect),"Retracting the docked keyboard restores complete display")
        XCTAssertLessThanOrEqual(c.engine.camera.projected(c.engine.cursor).y,stage.height+0.5)
        // Explicit whole-image view remains available without changing any host geometry.
        c.setCanvasLayout(.fit)
        let fitReady=await eventually{c.cameraPresentation==c.engine.camera.presentation}
        XCTAssertTrue(fitReady)
        XCTAssertLessThanOrEqual(c.cameraPresentation.rect.width,stage.width+0.5)
        XCTAssertLessThanOrEqual(c.cameraPresentation.rect.height,stage.height+0.5)
        XCTAssertEqual(c.cameraPresentation.stage,stage)
    }
    private func hitsSurfaceAfterLayout(_ h:UIViewController,_ w:UIWindow,_ surface:UIView,_ p:CGPoint)->Bool {
        h.view.layoutIfNeeded()
        guard let hit=w.hitTest(p,with:nil) else { return false }
        return hit===surface || hit.isDescendant(of:surface)
    }

}
#endif
