import Foundation
import XCTest
import Metal
import MetalKit
import CoreVideo
import AVFAudio
import SwiftUI
import UIKit
@testable import GDesk

// Original synthetic testsrc2 fixture (no camera, screenshots, user files, or
// network); same libx264 settings as Media/run.sh, resized to 96x64 / 64x96.
// Keep config and complete Annex B access units separate exactly as Rust ABI.
enum MediaVectors {
    // Synthetic 1204x2334 neutral luma, centred 1-pixel alternating stripes.
    static let retinaConfig = Data(base64Encoded:"AAAAAWdkEDKsuAmAJLz1CAAAAwAIAAADAeQgAAAAAWjuAQyyLA==")!
    static let retinaFrame = Data(base64Encoded:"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")!

    static let wide = [
        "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",
    ].map { Data(base64Encoded:$0)! }
    static let tall = [
        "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",
    ].map { Data(base64Encoded:$0)! }
}

final class NativeMediaTests: XCTestCase {
    func testRealMediaDecodeRenderAndGenerationIsolation() throws {
        guard let device=MTLCreateSystemDefaultDevice(), let painter=GDeskMetalPainter(device) else { throw XCTSkip("No Metal GPU in this simulator") }
        let events=Events()
        let media=GDeskMediaPipeline(onDecoded:events.ack,onFirstPresented:events.show,onFailure:events.failure)
        let handle:UInt64=78
        media.begin(handle:handle)
        defer {media.end(handle:handle)}
        func stream(_ gen:UInt64, _ w:Int,_ h:Int,_ fields:[Data]) throws {
            media.receive(handle:handle,generation:gen,event:"video \(gen) \(w) \(h) \(w) \(h)",payload:fields[0])
            for f in fields.dropFirst() {
                media.receive(handle:handle,generation:gen,event:"frame",payload:f)
                XCTAssertEqual(events.decoded.wait(timeout:.now()+5),.success,"Missing decoded ACK: \(events.values().1)")
            }
            let frame=try XCTUnwrap(media.frameForDisplay())
            XCTAssertEqual(frame.generation,gen);XCTAssertEqual(frame.displaySize,CGSize(width:w,height:h))
            XCTAssertEqual(CVPixelBufferGetWidth(frame.pixels),w);XCTAssertEqual(CVPixelBufferGetHeight(frame.pixels),h)
        }
        try stream(1,96,64,MediaVectors.wide)
        let stale=try XCTUnwrap(media.frameForDisplay())
        try stream(2,96,64,MediaVectors.wide)
        let warm=media.snapshot().decoderCreations
        XCTAssertEqual(warm,1,"Repeated config/IDR must reuse decoder")
        media.markSwitchRequested(handle:handle)
        media.receive(handle:handle,generation:2,event:"hot-app",payload:Data())
        XCTAssertNil(media.frameForDisplay())
        try stream(3,64,96,MediaVectors.tall)
        XCTAssertEqual(events.values().0,[1,1,1,2,2,2,3,3,3])
        XCTAssertTrue(events.values().1.isEmpty)
        media.didPresent(stale)
        XCTAssertEqual(events.values().2,0,"Obsolete drawable advanced UI")
        XCTAssertEqual(media.snapshot().presented,0,"Offscreen GPU work isn't presentation")
        let fresh=try XCTUnwrap(media.frameForDisplay())
        for frame in [stale,fresh]{
            let side=128
            let spec=MTLTextureDescriptor.texture2DDescriptor(pixelFormat:.bgra8Unorm,width:side,height:side,mipmapped:false)
            spec.usage=[.renderTarget,.shaderWrite,.shaderRead];spec.storageMode = .shared
            let tex=try XCTUnwrap(device.makeTexture(descriptor:spec))
            let cmd=try XCTUnwrap(painter.queue.makeCommandBuffer())
            painter.render(frame,texture:tex,command:cmd)
            cmd.commit();cmd.waitUntilCompleted()
            XCTAssertEqual(cmd.status,.completed)
            var bytes=[UInt8](repeating:0,count:side*side*4)
            bytes.withUnsafeMutableBytes{tex.getBytes($0.baseAddress!,bytesPerRow:side*4,from:MTLRegionMake2D(0,0,side,side),mipmapLevel:0)}
            func rgb(_ x:Int,_ y:Int)->Int{let i=(y*side+x)*4;return Int(bytes[i])+Int(bytes[i+1])+Int(bytes[i+2])}
            let edge=frame.displaySize.width>frame.displaySize.height ? rgb(64,3)+rgb(64,124):rgb(3,64)+rgb(124,64)
            XCTAssertLessThan(edge,12)
            XCTAssertGreaterThan((30..<98).map{rgb($0,64)}.reduce(0,+),1000,"Decoded pixels were blank")
        }
        #if targetEnvironment(simulator)
        XCTAssertEqual(media.snapshot().presentationMetricLabel,"GPU 完成（模拟器）")
        #endif
        XCTAssertEqual(media.snapshot().presented,0)
        media.end(handle:handle);XCTAssertNil(media.frameForDisplay())
    }
    /// Reproduce a real-device Metal completion with missing or late
    /// presentedTime callbacks. No simulated presentation is counted.
    func testDrawableCompletionReadinessDoesNotRequirePresentationTimestamp()throws{
        let events=Events()
        let media=GDeskMediaPipeline(onDecoded:events.ack,onFirstPresented:events.show,onDisplayReady:events.ready,onFailure:events.failure)
        let h:UInt64=83
        media.begin(handle:h)
        defer{media.end(handle:h)}
        media.receive(handle:h,generation:1,event:"video 1 64 96 64 96",payload:MediaVectors.tall[0])
        media.receive(handle:h,generation:1,event:"frame",payload:MediaVectors.tall[1])
        XCTAssertEqual(events.decoded.wait(timeout:.now()+3),.success)
        let old=try XCTUnwrap(media.frameForDisplay())
        XCTAssertNil(media.displayReady(handle:h,generation:1),"Decode by itself is not visible readiness")
        media.didRenderToDrawable(old)
        XCTAssertNotNil(media.displayReady(handle:h,generation:1))
        XCTAssertEqual(events.readyCount(),1);XCTAssertEqual(media.snapshot().presented,0)
        XCTAssertNil(media.snapshot().firstPresentedMS)
        media.didRenderToDrawable(old)
        media.didPresent(old) // a late actual presented callback
        XCTAssertEqual(events.readyCount(),1);XCTAssertEqual(media.snapshot().presented,1)
        media.receive(handle:h,generation:1,event:"hot-app",payload:Data())
        XCTAssertNil(media.displayReady(handle:h,generation:1))
        media.didRenderToDrawable(old);media.didPresent(old)
        XCTAssertEqual(events.readyCount(),1,"Stale command completion cannot resurrect an old capture")
        media.receive(handle:h,generation:2,event:"video 2 64 96 64 96",payload:MediaVectors.tall[0])
        media.receive(handle:h,generation:2,event:"frame",payload:MediaVectors.tall[1])
        XCTAssertEqual(events.decoded.wait(timeout:.now()+3),.success)
        let next=try XCTUnwrap(media.frameForDisplay())
        media.didRenderToDrawable(next)
        XCTAssertEqual(events.readyCount(),2);XCTAssertNotNil(media.displayReady(handle:h,generation:2))
        XCTAssertEqual(media.snapshot().presented,1,"Only the actual presented callback counts timestamps")
        media.end(handle:h)
        media.didRenderToDrawable(next);XCTAssertEqual(events.readyCount(),2)
        XCTAssertNil(media.displayReady(handle:h,generation:2))
    }

    /// Feed genuine decoded media through the same display/reducer code as the
    /// shipping app while deliberately delaying UI headers; unstarted real C
    /// handles isolate the test from production authentication and networking.
    @MainActor func testReadyHeaderReorderingFailureAndFreshHandle()async throws{
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap{$0 as? UIWindowScene}.first{$0.activationState == .foregroundActive})
        let original=scene.windows.first{$0.isKeyWindow}
        let suite="GDesk.readiness.fixture."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:suite))
        let store=DeskStore(defaults:defaults),input=GDeskInteractionController()
        let h=try store.prepareOfflineMediaFixture(),media=store.pipeline
        func newSession()->DeskSession{DeskSession(target:"offline",name:"离线",preferencesKey:"offline",kind:.desktop)}
        store.session=newSession()
        let window=UIWindow(windowScene:scene)
        window.rootViewController=UIHostingController(rootView:SessionScreen(input:input).environmentObject(store))
        window.makeKeyAndVisible()
        defer{
            store.scene(.background)
            window.isHidden=true;window.rootViewController=nil;original?.makeKeyAndVisible()
            defaults.removePersistentDomain(forName:suite)
        }
        func wait(_ seconds:Double=5,_ predicate:()->Bool)async->Bool{
            let end=Date().addingTimeInterval(seconds)
            while Date()<end && !predicate(){try? await Task.sleep(nanoseconds:40_000_000)}
            return predicate()
        }
        func delayedHeader(_ handle:UInt64,_ g:UInt64){
            // Deliver to media first, hold only main/UI header to intentionally
            // exercise the worst scheduling order. Actual GPU draw is mounted.
            media.receive(handle:handle,generation:g,event:"video \(g) 64 96 64 96",payload:MediaVectors.tall[0])
            media.receive(handle:handle,generation:g,event:"frame",payload:MediaVectors.tall[1])
        }
        delayedHeader(h,1)
        let rendered=await wait{media.displayReady(handle:h,generation:1) != nil}
        XCTAssertTrue(rendered);XCTAssertNil(store.session?.video);XCTAssertNil(store.session?.presented)
        store.consumeBridgeEvent(h,"video 1 64 96 64 96",Data())
        XCTAssertEqual(store.session?.presented,1,"Late header must reconcile a latched drawable immediately")
        XCTAssertFalse(store.inputEnabled)
        store.transport.receive(h,1,"screens [[1,\"fixture\"]]",Data())
        let allowed=await wait{store.inputEnabled}
        XCTAssertTrue(allowed)
        let previousSession=store.session?.id
        delayedHeader(h,2)
        let newer=await wait{media.displayReady(handle:h,generation:2) != nil && store.session?.presented==nil}
        XCTAssertTrue(newer,"New actual generation disables obsolete visible coordinates pending its header")
        XCTAssertFalse(store.inputEnabled)
        store.consumeBridgeEvent(h,"video 1 64 96 64 96",Data())
        XCTAssertNil(store.session?.presented)
        store.consumeBridgeEvent(h,"video 2 64 96 64 96",Data())
        XCTAssertEqual(store.session?.presented,2);XCTAssertTrue(store.inputEnabled)
        XCTAssertEqual(store.session?.id,previousSession)
        store.transport.receive(h,2,"error fixture transport failed",Data())
        let failed=await wait{store.connection == .offline && !store.inputEnabled}
        XCTAssertTrue(failed);XCTAssertNil(store.session?.presented)
        XCTAssertNil(media.displayReady(handle:h,generation:2))
        // Avoid the production foreground reconnect policy in an offline test.
        // Closed still goes through the genuine reducer and handle destruction.
        store.scene(.inactive)
        store.transport.receive(h,2,"closed",Data())
        let closed=await wait{store.session==nil && !store.transport.valid(h)}
        XCTAssertTrue(closed)
        store.notice=nil;store.scene(.active)
        var later:UInt64?
        let deadline=Date().addingTimeInterval(3)
        while later==nil && Date()<deadline {
            later=try? store.prepareOfflineMediaFixture()
            if later==nil{try await Task.sleep(nanoseconds:40_000_000)}
        }
        let fresh=try XCTUnwrap(later)
        XCTAssertNotEqual(fresh,h);store.session=newSession()
        store.consumeBridgeEvent(h,"video 99 64 96 64 96",Data())
        XCTAssertNil(store.session?.video,"Prior handle cannot mutate a replacement session")
        store.transport.receive(fresh,0,"screens [[1,\"fixture\"]]",Data())
        store.transport.receive(fresh,1,"video 1 64 96 64 96",MediaVectors.tall[0])
        store.transport.receive(fresh,1,"frame",MediaVectors.tall[1])
        let reopened=await wait{store.session?.presented==1 && store.inputEnabled}
        XCTAssertTrue(reopened);XCTAssertNotEqual(store.session?.id,previousSession)
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
        print("DISPLAY_READY_REGRESSION old gen2 failure → new handle gen1, late headers, no live coordinator")
    }
    func testRetinaH264DecodeAndPixelDetail() throws {
        let codec=GDeskH264Decoder()
        try codec.startStream(MediaVectors.retinaConfig)
        var decoded:CVPixelBuffer?,display=CGSize.zero,aperture=CGRect.zero
        try codec.decode(MediaVectors.retinaFrame,at:0){pixels,size,crop in
            decoded=pixels;display=size;aperture=crop
        }
        let pixels=try XCTUnwrap(decoded)
        XCTAssertEqual(display,CGSize(width:1204,height:2334))
        XCTAssertGreaterThanOrEqual(CVPixelBufferGetWidth(pixels),1204)
        XCTAssertGreaterThanOrEqual(CVPixelBufferGetHeight(pixels),2334)
        let device=try XCTUnwrap(MTLCreateSystemDefaultDevice()),painter=try XCTUnwrap(GDeskMetalPainter(device))
        let desc=MTLTextureDescriptor.texture2DDescriptor(pixelFormat:.bgra8Unorm,width:1204,height:2334,mipmapped:false)
        desc.storageMode = .shared;desc.usage=[.shaderRead,.shaderWrite,.renderTarget]
        let texture=try XCTUnwrap(device.makeTexture(descriptor:desc))
        let cmd=try XCTUnwrap(painter.queue.makeCommandBuffer())
        let frame=GDeskVideoFrame(handle:1,generation:1,serial:1,pixels:pixels,displaySize:display,cleanAperture:aperture)
        painter.render(frame,texture:texture,command:cmd);cmd.commit();cmd.waitUntilCompleted()
        XCTAssertEqual(cmd.status,.completed)
        var row=[UInt8](repeating:0,count:128*4)
        row.withUnsafeMutableBytes{texture.getBytes($0.baseAddress!,bytesPerRow:128*4,from:MTLRegionMake2D(538,1167,128,1),mipmapLevel:0)}
        let luma=(0..<128).map{Int(row[$0*4+1])}
        let transitions=zip(luma,luma.dropFirst()).filter{abs($0-$1)>100}.count
        XCTAssertGreaterThan(transitions,110,"Native-resolution decoder+Metal path must preserve fine alternating pixel detail")
        print("RETINA_DETAIL decoded=\(CVPixelBufferGetWidth(pixels))x\(CVPixelBufferGetHeight(pixels)) display=\(display) contrast transitions=\(transitions)/127")
    }
    func testDirectRetinaCropGeometryAndOnePixelFitting() throws {
        let cover=GDeskDrawablePlacement(rect:CGRect(x:-150,y:0,width:400,height:200),
            stage:CGSize(width:100,height:200),source:CGSize(width:200,height:100))
        let texture=CGSize(width:300,height:600)
        let full=try XCTUnwrap(cover.pixelRect(texture:texture,display:cover.source))
        XCTAssertEqual(full,CGRect(x:-450,y:0,width:1200,height:600))
        XCTAssertEqual(full.intersection(CGRect(origin:.zero,size:texture)),CGRect(origin:.zero,size:texture))
        XCTAssertEqual(full.width/full.height,2)
        XCTAssertNil(cover.pixelRect(texture:texture,display:CGSize(width:100,height:200)),"Old camera source must not stretch a new portrait decoded frame")
        let pan=GDeskDrawablePlacement(rect:CGRect(x:0,y:-100,width:200,height:400),
            stage:CGSize(width:200,height:100),source:CGSize(width:100,height:200))
        XCTAssertEqual(pan.pixelRect(texture:CGSize(width:600,height:300),display:pan.source),
                       CGRect(x:0,y:-600,width:600,height:1200))
        let centered=GDeskAspectFit.rasterRect(CGSize(width:96,height:64),in:CGRect(x:0,y:0,width:97,height:64))
        XCTAssertEqual(centered.width,96);XCTAssertEqual(centered.height,64)
        XCTAssertEqual(centered.origin.x,1,"Odd letterbox must not translate a 1:1 image by half a physical pixel")
    }
    /// Mount the shipping session with an offline in-process store. Test both
    /// physical-layout orientations allowed by the OS and actual keyboard
    /// controls/responder, not a manual fake remote viewport update.
    @MainActor func testShippingSessionKeyboardViewportRemainsStableAcrossRotation() async throws {
        let scene=try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap{$0 as? UIWindowScene}
            .first{$0.activationState == .foregroundActive})
        let original=try XCTUnwrap(scene.windows.first{$0.isKeyWindow})
        let initial=try XCTUnwrap(DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation))
        let suite="GDesk.native.viewport."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:suite))
        let store=DeskStore(defaults:defaults),input=GDeskInteractionController()
        var session=DeskSession(target:"fixture",name:"离线",preferencesKey:"fixture",kind:.desktop)
        session.video=DeskVideoInfo("video 1 1920 1080 1920 1080")
        session.presented=1;session.controlReady=true;session.text=true
        store.session=session
        let oldIdle=UIApplication.shared.isIdleTimerDisabled
        let window=UIWindow(windowScene:scene)
        let host=UIHostingController(rootView:SessionScreen(input:input).environmentObject(store))
        window.rootViewController=host;window.makeKeyAndVisible()
        defer {
            input.closeKeyboard();window.endEditing(true);window.isHidden=true;window.rootViewController=nil
            original.makeKeyAndVisible();UIApplication.shared.isIdleTimerDisabled=oldIdle
            defaults.removePersistentDomain(forName:suite)
        }
        func views(_ v:UIView)->[UIView]{[v]+v.subviews.flatMap(views)}
        func wait(_ seconds:Double,_ predicate:()->Bool)async->Bool{
            let end=Date().addingTimeInterval(seconds)
            while Date()<end && !predicate(){try? await Task.sleep(nanoseconds:50_000_000)}
            return predicate()
        }
        func coherentCanvas()->Bool{
            guard let v=store.currentViewport else{return false}
            let p=input.cameraPresentation.stage
            let scale=scene.screen.scale
            return abs(p.width*scale-CGFloat(v.widthPX))<2 && abs(p.height*scale-CGFloat(v.heightPX))<2 && input.engine.enabled
        }
        let ready=await wait(3){coherentCanvas()}
        XCTAssertTrue(ready,"Shipping mounted scene must enable local fixture input: viewport=\(String(describing:store.currentViewport)), store=\(store.inputEnabled), engine=\(input.engine.enabled), scene=\(scene.activationState.rawValue), application=\(UIApplication.shared.applicationState.rawValue)")
        guard ready else{return}
        let ime=try XCTUnwrap(views(host.view).compactMap{$0 as? GDeskIMEView}.first)
        func checkKeyboards(_ name:String)async throws{
            let settled=await wait(2){coherentCanvas()}
            XCTAssertTrue(settled,"Scene geometry and actual laid-out camera must agree before testing the keyboard")
            guard settled else{return}
            let baseline=try XCTUnwrap(store.currentViewport)
            let stage=input.cameraPresentation.stage
            let rect=input.cameraPresentation.rect
            XCTAssertEqual(store.session?.id,session.id)
            input.floating=false;input.choose(.computer)
            let docked=await wait(2){views(host.view).contains{($0 as? UIButton)?.currentTitle=="A" && $0.bounds.width>0} && input.engine.camera.bottomOcclusion>20}
            XCTAssertTrue(docked,"Real docked keyboard must reserve a measured bottom region")
            try await Task.sleep(nanoseconds:400_000_000)
            XCTAssertEqual(store.currentViewport,baseline)
            XCTAssertEqual(input.cameraPresentation.stage,stage)
            if rect.maxY<=input.engine.camera.visibleBottom+0.5{XCTAssertEqual(input.cameraPresentation.rect.midY,rect.midY,accuracy:0.5)}
            else{XCTAssertLessThan(input.cameraPresentation.rect.midY,rect.midY,"Overlapping full-height and landscape images must really move up")}
            XCTAssertEqual(input.cameraPresentation.rect.width,rect.width,accuracy:0.5)
            XCTAssertEqual(input.cameraPresentation.rect.height,rect.height,accuracy:0.5)
            XCTAssertLessThanOrEqual(input.cameraPresentation.rect.maxY,input.engine.camera.visibleBottom+0.5)
            let dockedHeight=input.engine.camera.bottomOcclusion
            input.closeKeyboard()
            let retracted=await wait(2){input.engine.camera.bottomOcclusion==0 && input.cameraPresentation.rect==rect}
            XCTAssertTrue(retracted)
            input.floating=true;input.choose(.computer)
            let floating=await wait(2){views(host.view).contains{($0 as? UIButton)?.currentTitle=="A" && $0.bounds.width>0}}
            XCTAssertTrue(floating)
            XCTAssertEqual(input.engine.camera.bottomOcclusion,0)
            XCTAssertEqual(input.cameraPresentation.rect,rect,"Floating keyboard overlays without pushing the canvas")
            XCTAssertEqual(store.currentViewport,baseline)
            input.closeKeyboard()
            input.choose(.system)
            let focused=await wait(2){ime.isFirstResponder}
            XCTAssertTrue(focused,"Actual native IME responder must focus")
            try await Task.sleep(nanoseconds:650_000_000)
            XCTAssertEqual(store.currentViewport,baseline,"Keyboard does not renegotiate remote viewport")
            XCTAssertEqual(input.cameraPresentation.stage,stage)
            let imeHeight=input.engine.camera.bottomOcclusion
            if imeHeight>20 {
                let visible=input.engine.camera.visibleBottom
                let keepAnchor=store.session?.app == true && stage.height>stage.width && rect.height>visible
                if keepAnchor {
                    XCTAssertLessThanOrEqual(input.engine.camera.projected(input.engine.cursor).y,visible+0.5)
                    XCTAssertLessThanOrEqual(input.cameraPresentation.rect.minY,rect.minY+0.5)
                }else{
                    if rect.maxY<=visible+0.5{XCTAssertEqual(input.cameraPresentation.rect.midY,rect.midY,accuracy:0.5)}
                    else{XCTAssertLessThan(input.cameraPresentation.rect.midY,rect.midY)}
                    XCTAssertLessThanOrEqual(input.cameraPresentation.rect.maxY,visible+0.5)
                }
                XCTAssertEqual(input.cameraPresentation.rect.width,rect.width,accuracy:0.5)
                XCTAssertEqual(input.cameraPresentation.rect.height,rect.height,accuracy:0.5)
            }else{
                XCTAssertEqual(input.cameraPresentation.rect,rect,"Undocked/hardware IME should not reserve fictitious space")
            }
            input.closeKeyboard()
            let restored=await wait(2){input.engine.camera.bottomOcclusion==0 && input.cameraPresentation.rect==rect}
            XCTAssertTrue(restored)
            XCTAssertEqual(store.currentViewport,baseline)
            print("SESSION_KEYBOARD_OCCLUSION \(name) docked=\(dockedHeight) system=\(imeHeight)")
            print("SESSION_KEYBOARD_VIEWPORT \(name) stable \(baseline.widthPX)x\(baseline.heightPX)")
        }
        func checkApp(_ label:String)async throws{
            store.session?.app=true;store.session?.appInteractive=true
            store.session?.video=DeskVideoInfo("video 1 1200 1800 1200 1800 1")
            store.session?.direct=true
            let protected=await wait(3){
                let safe=DeskSceneCanvas.contentInsets(window.safeAreaInsets,stage:window.bounds.size,protected:true)
                let expected=CGSize(width:window.bounds.width-safe.left-safe.right,height:window.bounds.height-safe.top-safe.bottom)
                return coherentCanvas() && abs(input.cameraPresentation.stage.width-expected.width)<1 && abs(input.cameraPresentation.stage.height-expected.height)<1
            }
            XCTAssertTrue(protected,"Single-app canvas uses the real safe display edges")
            let stage=input.cameraPresentation.stage
            let w=max(2,Int(stage.width*2)),h=max(2,Int(stage.height*2))
            store.session?.video=DeskVideoInfo("video 1 \(w) \(h) \(w) \(h) 1")
            let newSource=await wait(2){input.cameraPresentation.source==CGSize(width:w,height:h)}
            XCTAssertTrue(newSource)
            try await checkKeyboards(label+" 单应用")
            store.setAvoidDisplayObstructions(false)
            let full=await wait(2){coherentCanvas() && input.cameraPresentation.stage==window.bounds.size}
            XCTAssertTrue(full,"Turning prevention off restores full-screen canvas")
            store.setAvoidDisplayObstructions(true)
            store.session?.app=false;store.session?.appInteractive=false;store.session?.direct=false
            store.session?.video=DeskVideoInfo("video 1 1920 1080 1920 1080")
            let desktop=await wait(2){coherentCanvas() && input.cameraPresentation.source==CGSize(width:1920,height:1080) && input.cameraPresentation.stage==window.bounds.size}
            XCTAssertTrue(desktop)
        }
        try await checkKeyboards(initial.title)
        try await checkApp(initial.title)
        let prior=try XCTUnwrap(store.currentViewport)
        if UIDevice.current.userInterfaceIdiom == .pad {
            XCTAssertNil(views(window).compactMap{$0 as? DeskRotateNativeButton}.first,"iPad follows system rotation only")
            XCTAssertTrue(coherentCanvas())
            XCTAssertEqual(store.session?.id,session.id)
            return
        }
        func menuRotate()async throws{
            if let handle=views(window).compactMap({$0 as? DeskToolbarNativeButton}).first(where:{$0.accessibilityIdentifier=="session.toolbar.expand"}){
                handle.sendActions(for:.touchUpInside)
            }
            _=await wait(2){views(window).compactMap{$0 as? DeskToolbarCommandButton}.contains{$0.accessibilityIdentifier=="session.tools" && $0.isEnabled}}
            let more=try XCTUnwrap(views(window).compactMap{$0 as? DeskToolbarCommandButton}.first{$0.accessibilityIdentifier=="session.tools"})
            more.sendActions(for:.touchUpInside)
            _=await wait(3){views(window).compactMap{$0 as? DeskRotateNativeButton}.contains{$0.isEnabled}}
            let rotate=try XCTUnwrap(views(window).compactMap{$0 as? DeskRotateNativeButton}.first{$0.isEnabled})
            rotate.sendActions(for:.touchUpInside)
        }
        try await menuRotate()
        let rotated=await wait(4) {
            DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)==initial.opposite &&
            store.currentViewport != prior && coherentCanvas()
        }
        if rotated {
            try await checkKeyboards(initial.opposite.title)
            try await checkApp(initial.opposite.title)
            try await menuRotate()
            let returned=await wait(4){DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)==initial && store.currentViewport==prior && coherentCanvas()}
            XCTAssertTrue(returned,"Returning screen restores actual remote viewport")
            XCTAssertEqual(store.session?.id,session.id,"Orientation doesn't replace the remote session")
        }else{
            XCTFail("Actual full-screen iPhone rotation should work")
        }
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
    }
    func testNativeSilentOpusDecodeWithoutPlayback() throws {
        let decoder=try GDeskOpusDecoder()
        for i in 0..<6{
            let pcm=try XCTUnwrap(decoder.decode(Data([0xf4,0xff,0xfe])))
            XCTAssertEqual(pcm.format.sampleRate,48_000)
            XCTAssertEqual(pcm.format.channelCount,2)
            if i>0{XCTAssertEqual(pcm.frameLength,480)}else{XCTAssertTrue((1...480).contains(pcm.frameLength))}
            let ptr=try XCTUnwrap(pcm.floatChannelData)
            for c in 0..<2 { XCTAssertTrue((0..<Int(pcm.frameLength)).allSatisfy{abs(ptr[c][$0])<0.0001}) }
        }
    }
    /// This is a view test, not a network session. The mounted SessionScreen
    /// receives exactly the real H.264 AU fixture used by the decoder test.
    @MainActor func testHostedSessionScreenWithRealDecodedFixture() async throws {
        guard let scene=UIApplication.shared.connectedScenes.compactMap({$0 as? UIWindowScene}).first(where:{$0.activationState == .foregroundActive}) else {
            throw XCTSkip("Requires foreground hosted iOS app")
        }
        let suite="GDesk.media.fixture."+UUID().uuidString
        let defaults=try XCTUnwrap(UserDefaults(suiteName:suite))
        let store=DeskStore(defaults:defaults)
        let syntheticHandle=try store.prepareOfflineMediaFixture()
        let media=store.pipeline // A genuine isolated C handle, never started.
        let videoEvent="video 1 64 96 64 96"
        var session=DeskSession(target:"offline-fixture",name:"离线测试画面",preferencesKey:"offline-fixture",kind:.desktop)
        session.status="正在解码合成测试画面…"
        store.session=session
        media.begin(handle:syntheticHandle)
        media.markConnectRequested(handle:syntheticHandle)
        let previous=scene.windows.first(where:{$0.isKeyWindow})
        let oldIdle=UIApplication.shared.isIdleTimerDisabled
        let window=UIWindow(windowScene:scene)
        let host=UIHostingController(rootView:
            ZStack(alignment:.bottom){
                SessionScreen().environmentObject(store)
                Text("离线测试画面 · SYNTHETIC VIDEO")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.white)
                    .padding(10)
                    .background(.black.opacity(0.85),in:Capsule())
                    .padding(.bottom,18)
                    .allowsHitTesting(false)
            }
        )
        window.rootViewController=host
        window.makeKeyAndVisible()
        defer {
            store.endSession("结束离线测试",reconnect:false)
            window.isHidden=true
            window.rootViewController=nil
            previous?.makeKeyAndVisible()
            UIApplication.shared.isIdleTimerDisabled=oldIdle
            defaults.removePersistentDomain(forName:suite)
        }
        // Same validated transport.receive used by the production C ABI:
        // initial video may precede screens. No real server is contacted.
        store.transport.receive(syntheticHandle,1,videoEvent,MediaVectors.tall[0])
        for frame in MediaVectors.tall.dropFirst() {
            store.transport.receive(syntheticHandle,1,"frame",frame)
        }
        let deadline=DispatchTime.now().uptimeNanoseconds+10_000_000_000
        while (store.session?.presented != 1 || media.snapshot().presented==0) && DispatchTime.now().uptimeNanoseconds < deadline {
            try await Task.sleep(nanoseconds:50_000_000)
        }
        XCTAssertEqual(store.session?.presented,1,"The actual mounted renderer clears loading without a host Ready yet")
        XCTAssertFalse(store.inputEnabled,"Frames arriving before screens must not alone authorize control")
        store.transport.receive(syntheticHandle,1,"screens [[1,\"fixture\"]]",Data())
        for _ in 0..<40 {
            if store.inputEnabled{break}
            try await Task.sleep(nanoseconds:50_000_000)
        }
        XCTAssertTrue(store.inputEnabled,"A late real screens reducer event opens control for the already-ready generation")
        XCTAssertEqual(store.session?.presented,1)
        store.transport.receive(syntheticHandle,1,videoEvent,MediaVectors.tall[0])
        try await Task.sleep(nanoseconds:80_000_000)
        XCTAssertEqual(store.session?.presented,1,"Duplicate video header cannot revive loading")
        store.noteModeSent("{\"size\":5}")
        XCTAssertEqual(store.session?.presented,1,"An older host reusing the same stream after Mode must keep the picture ready")

        let stats=media.snapshot()
        XCTAssertEqual(stats.decoded,3)
        XCTAssertEqual(stats.decodedPixelSize,CGSize(width:64,height:96),"Real VT output pixel buffer must preserve coded sizes")
        func metalView(_ view:UIView)->MTKView? {
            if let metal=view as? MTKView{return metal}
            return view.subviews.lazy.compactMap{metalView($0)}.first
        }
        let metal=try XCTUnwrap(metalView(host.view))
        let nativeScale=metal.traitCollection.displayScale
        let expect=CGSize(width:(metal.bounds.width*nativeScale).rounded(),height:(metal.bounds.height*nativeScale).rounded())
        XCTAssertEqual(metal.drawableSize,expect)
        XCTAssertEqual(stats.drawablePixelSize,expect,"Actual rendered Metal drawable must be Retina sized, not just UIKit points")
        let expectedFit=GDeskAspectFit.rasterRect(stats.displaySize,in:CGRect(origin:.zero,size:expect)).size
        let presentDeadline=DispatchTime.now().uptimeNanoseconds+1_500_000_000
        while media.snapshot().renderedPixelSize != expectedFit && DispatchTime.now().uptimeNanoseconds<presentDeadline {
            try await Task.sleep(nanoseconds:40_000_000)
        }
        XCTAssertEqual(media.snapshot().renderedPixelSize,expectedFit,"Default complete display fits the whole decoded video without stretching or cropping")
        XCTAssertEqual(store.currentViewport?.widthPX,Int(expect.width))
        XCTAssertEqual(store.currentViewport?.heightPX,Int(expect.height))
        // Rotation is deliberately inside More, not a redundant rail button.
        // The actual menu action/orientation transitions are covered in RotationTests.
        func rotateButton(_ view:UIView)->DeskRotateNativeButton? {
            if let button=view as? DeskRotateNativeButton{return button}
            return view.subviews.lazy.compactMap{rotateButton($0)}.first
        }
        XCTAssertNil(rotateButton(host.view),"No permanent rotation button in the compact toolbar")
        XCTAssertGreaterThan(nativeScale,1,"This Retina simulator exercises actual multi-pixel rendering")
        print("RETINA_DRAWABLE points=\(metal.bounds.size) scale=\(nativeScale) drawable=\(stats.drawablePixelSize) decoded=\(stats.decodedPixelSize)")
        XCTAssertGreaterThan(stats.presented,0,"Mounted real Metal view did not complete/present")
        XCTAssertNotNil(stats.firstPresentedMS)
        guard stats.presented>0 else{return}
        // Readiness is supplied by the real store/renderer, never patched in
        // by this fixture. The visual label explicitly marks synthetic pixels.
        XCTAssertEqual(store.session?.displayPixels,stats.displaySize)
        XCTAssertEqual(store.session?.presented,stats.generation)
        XCTAssertNotNil(media.displayReady(handle:syntheticHandle,generation:1))
        XCTAssertFalse(defaults.bool(forKey:"desk.auto.connect"))
        try await Task.sleep(nanoseconds:400_000_000)
        // XCUIScreen screenshot is restricted to UI-test runners. Let the
        // externally managed simulator compositor capture this mounted window.
        // Temporary marker is in this test app's sandbox; no production hook.
        let ready=URL(fileURLWithPath:NSTemporaryDirectory()).appendingPathComponent("GDesk-session-fixture-ready.txt")
        defer { try? FileManager.default.removeItem(at:ready) }
        let marker="GD_SESSION_FIXTURE_READY presented=\(stats.presented) decoded=\(stats.decoded) [synthetic offline]\n"
        try Data(marker.utf8).write(to:ready,options:.atomic)
        NSLog("%@",marker)
        FileHandle.standardOutput.write(Data(marker.utf8))
        try await Task.sleep(nanoseconds:8_000_000_000)
    }
    private final class Events: @unchecked Sendable {
        private let lock=NSLock()
        private var acks=[UInt64](),errors=[String](),presented=0,readyEvents=0
        let decoded=DispatchSemaphore(value:0)
        func ack(_ h:UInt64,_ g:UInt64){lock.lock();acks.append(g);lock.unlock();decoded.signal()}
        func show(_ h:UInt64,_ g:UInt64){lock.lock();presented+=1;lock.unlock()}
        func ready(_ h:UInt64,_ g:UInt64){lock.lock();readyEvents+=1;lock.unlock()}
        func readyCount()->Int{lock.lock();defer{lock.unlock()};return readyEvents}
        func failure(_ h:UInt64,_ msg:String){lock.lock();errors.append(msg);lock.unlock()}
        func values()->([UInt64],[String],Int){lock.lock();defer{lock.unlock()};return(acks,errors,presented)}
    }
}
