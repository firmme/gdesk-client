#if GDESK_INPUT_HOST_TESTS
import Foundation
import CoreGraphics

// swiftc -D GDESK_INPUT_HOST_TESTS GDesk/Interaction/{InputWire,InputEngine}.swift Tests/Interaction/HostTests.swift -o "$TMPDIR/gdesk-input-tests"
private final class Trace {
    var messages = [String]()
    let e = GDeskInputEngine()
    init(mac:Bool = false, mode:GDeskPointerMode = .trackpad) {
        e.geometry(stage:CGSize(width:400,height:800),source:CGSize(width:1920,height:1080))
        e.setMode(mode)
        e.route(enabled:true,mac:mac,singleApp:false,epoch:0,text:true)
        e.send = { [weak self] in self?.messages.append($0) }
    }
    func action(_ line:String) -> Any {
        let value = try! JSONSerialization.jsonObject(with:Data(line.utf8),options:.fragmentsAllowed)
        if let scoped = (value as? [String:Any])?["AppScoped"] as? [String:Any] { return scoped["action"]! }
        return value
    }
    func arrays(_ key:String)->[[Any]] { messages.compactMap { (action($0) as? [String:Any])?[key] as? [Any] } }
    func keys()->[String] { arrays("Key").map { "\($0[0])/\(($0[1] as! NSNumber).boolValue)" } }
    func taps(_ type:Int)->Int { arrays("Button").filter { ($0[0] as! NSNumber).intValue == type && ($0[1] as! NSNumber).boolValue }.count }
    func reset() { messages.removeAll() }
}
private func pt(_ x:Double,_ y:Double)->CGPoint { CGPoint(x:x,y:y) }
private func assertThat(_ b:@autoclosure ()->Bool,_ line:Int = #line) {
    if !b() { fatalError("input regression at HostTests:\(line)") }
}
private func close(_ a:CGFloat,_ b:CGFloat)->Bool { abs(a-b)<0.0001 }
@main enum GDeskInputTests {
    static func main() {
        var passed = 0
        func test(_ name:String,_ body:()->Void) { body();passed+=1;print("PASS \(name)") }
        test("aspect-fit black bars rejected only in direct mode; four corners normalized") {
            let r = Trace(mode:.direct)
            assertThat(r.e.camera.rect == CGRect(x:0,y:287.5,width:400,height:225))
            for p in [pt(5,5),pt(399,799)] {
                r.e.touchDown([1:p],at:1);r.e.touchUp([1:p],at:1.15)
            }
            assertThat(r.messages.isEmpty)
            for (i,p) in [pt(0,287.5),pt(400,287.5),pt(0,512.5),pt(400,512.5)].enumerated() {
                let t = Double(i)+2
                r.e.touchDown([1:p],at:t);r.e.touchUp([1:p],at:t+0.1)
                let pos = r.arrays("Button").last![2] as! [String:NSNumber]
                assertThat(pos["x"]!.intValue == (i%2==1 ? 65535:0))
                assertThat(pos["y"]!.intValue == (i>=2 ? 65535:0))
            }
        }
        test("relative motion and click work in letterbox without cursor warp") {
            let r=Trace()
            r.e.touchDown([1:pt(10,5)],at:0);r.e.touchMove([1:pt(50,5)],at:0.08)
            r.e.touchUp([1:pt(50,5)],at:0.1);r.e.tick(at:0.11)
            r.e.touchDown([1:pt(200,50)],at:1);r.e.touchUp([1:pt(200,50)],at:1.1)
            assertThat(close(r.e.cursor.x,0.6));assertThat(close(r.e.cursor.y,0.5));assertThat(r.taps(0)==1)
            assertThat(r.arrays("Button").count==2)
        }
        test("move is frame coalesced; button flushes pending move before down; seq monotonic") {
            let r=Trace()
            r.e.touchDown([1:pt(0,200)],at:1)
            for i in 1...100 { r.e.touchMove([1:pt(Double(i),200)],at:1+Double(i)/1000) }
            assertThat(r.messages.isEmpty)
            r.e.button(0,down:true,source:"hardware");r.e.button(0,down:false,source:"hardware")
            assertThat(r.messages.count==3)
            for (i,s) in r.messages.enumerated() { assertThat(s.contains("\"seq\":\(i+1)")) }
        }
        test("direct one-finger swipe scrolls and deliberate long hold drags") {
            let r=Trace();r.e.setMode(.direct)
            let p=pt(200,400),q=pt(200,330)
            r.e.touchDown([1:p],at:1);r.e.touchMove([1:q],at:1.1);r.e.touchUp([1:q],at:1.12)
            assertThat(!r.arrays("Scroll").isEmpty && r.arrays("Button").isEmpty)
            r.reset();r.e.touchDown([1:p],at:2);r.e.touchMove([1:q],at:2.6);r.e.touchUp([1:q],at:2.7)
            assertThat(r.arrays("Scroll").isEmpty && r.arrays("Button").count==2)
        }
        test("double tap holds left for drag; multiple fingers cancels drag without stray click") {
            let r=Trace(), p=pt(100,100)
            r.e.touchDown([1:p],at:1);r.e.touchUp([1:p],at:1.07)
            r.e.touchDown([2:p],at:1.2);r.e.touchMove([2:pt(125,122)],at:1.26)
            r.e.touchDown([3:pt(205,210)],at:1.3)
            r.e.touchUp([2:pt(125,122),3:pt(205,210)],at:1.34)
            assertThat(r.taps(0)==2 && r.taps(1)==0);assertThat(r.arrays("Button").count==4)
        }
        test("two-finger tap right-click; late second finger or a moving survivor cannot click") {
            let r=Trace()
            func tap(_ t:Double,_ gap:Double,_ move:Double) {
                r.e.touchDown([1:pt(10,100)],at:t);r.e.touchDown([2:pt(50,100)],at:t+gap)
                r.e.touchUp([2:pt(50,100)],at:t+gap+0.02);r.e.touchUp([1:pt(10+move,100)],at:t+gap+0.08)
            }
            tap(1,0.04,0);tap(2,0.21,0);tap(3,0.04,22)
            assertThat(r.taps(1)==1 && r.taps(0)==0)
        }
        test("right click feedback once at the actual target, only touch haptics") {
            let r=Trace(mode:.direct)
            var feedback=[(CGPoint,Bool)]()
            r.e.rightClickFeedback={point,touch in feedback.append((point,touch))}
            let p=pt(100,400),q=pt(140,400)
            r.e.touchDown([1:p],at:1);r.e.touchUp([1:p],at:1.6)
            assertThat(feedback.count==1 && feedback[0].1 && close(feedback[0].0.x,0.25))
            r.e.touchDown([1:p,2:q],at:2);r.e.touchUp([1:p,2:q],at:2.1)
            assertThat(feedback.count==2 && feedback[1].1 && close(feedback[1].0.x,0.3))
            r.e.touchDown([1:p],at:3);r.e.touchMove([1:q],at:3.6);r.e.touchUp([1:q],at:3.7)
            r.e.touchDown([1:p],at:4);r.e.touchUp([1:p],at:4.1)
            assertThat(feedback.count==2)
            _=r.e.hardwareMouse(q)
            r.e.button(1,down:true,source:"mouse:1")
            r.e.button(1,down:true,source:"mouse:1")
            r.e.button(1,down:false,source:"mouse:1")
            assertThat(feedback.count==3 && !feedback[2].1 && close(feedback[2].0.x,0.35))
            r.e.route(enabled:false,mac:false,singleApp:false,epoch:0,text:true)
            r.e.button(1,down:true,source:"mouse:1")
            assertThat(feedback.count==3 && r.taps(1)==3)
        }
        test("axis locked both ways; Windows HWHEEL sign; ordinary scroll never becomes pinch") {
            let r=Trace()
            r.e.touchDown([1:pt(70,50),2:pt(120,50)],at:1)
            r.e.touchMove([1:pt(110,53),2:pt(160,58)],at:1.05)
            r.e.touchMove([1:pt(105,70),2:pt(210,96)],at:1.1)
            r.e.touchUp([1:pt(105,70),2:pt(210,96)],at:1.12)
            assertThat(r.e.camera.zoom==1);assertThat((r.arrays("Scroll").first![0] as! NSNumber).intValue == -120)
            assertThat(r.arrays("Scroll").allSatisfy{ ($0[1] as! NSNumber).intValue==0 })
            let n=Trace(mac:true)
            n.e.touchDown([1:pt(20,20),2:pt(70,20)],at:0)
            n.e.touchMove([1:pt(21,65),2:pt(72,65)],at:0.05)
            assertThat((n.arrays("Scroll").first![1] as! NSNumber).intValue==45)
        }
        test("released flick decelerates and new touch cancels inertia") {
            let r=Trace(mac:true)
            let a=[1:pt(20,20),2:pt(70,20)], b=[1:pt(20,66),2:pt(70,66)]
            r.e.touchDown(a,at:1);r.e.touchMove(b,at:1.04);r.e.touchUp(b,at:1.05)
            let num=r.arrays("Scroll").count;r.e.tick(at:1.07);assertThat(r.arrays("Scroll").count>num)
            r.e.touchDown([4:pt(150,40)],at:1.09);r.reset();r.e.tick(at:1.11)
            assertThat(r.arrays("Scroll").isEmpty);assertThat(!r.e.needsTick)
        }
        test("pinch preserves focal point; zoomed pan clamps; rotation resets fit") {
            let r=Trace()
            let a=[1:pt(100,400),2:pt(140,400)], b=[1:pt(80,400),2:pt(160,400)]
            let old=r.e.camera.normalized(pt(120,400),clamp:true)!
            r.e.touchDown(a,at:1);r.e.touchMove(b,at:1.08)
            assertThat(close(r.e.camera.zoom,2))
            let now=r.e.camera.normalized(pt(120,400),clamp:true)!
            assertThat(close(old.x,now.x) && close(old.y,now.y))
            r.e.touchUp(b,at:1.1);assertThat(r.arrays("Scroll").isEmpty && r.taps(1)==0)
            r.e.geometry(stage:CGSize(width:800,height:400),source:CGSize(width:1920,height:1080))
            assertThat(r.e.camera.zoom==1 && r.e.camera.pan == .zero)
        }
        test("physical iPad trackpad pinch has zero touches and emits no remote zoom keystrokes") {
            let r=Trace(mac:true), p=pt(120,400)
            r.e.hardwarePinch(from:p,to:p,ratio:1.75)
            assertThat(close(r.e.camera.zoom,1.75) && r.messages.isEmpty)
            r.e.hardwarePinch(from:p,to:p,ratio:0.2)
            assertThat(r.e.camera.zoom==1 && r.e.camera.pan == .zero)
        }
        test("three-finger navigation uses destination OS, not controller; switcher desktop only") {
            func gesture(_ r:Trace,_ delta:Double,_ pinch:Bool) {
                let a=[1:pt(70,90),2:pt(140,90),3:pt(210,90)]
                let b=pinch ? [1:pt(125,90),2:pt(140,90),3:pt(155,90)]
                    : [1:pt(70+delta,90),2:pt(140+delta,90),3:pt(210+delta,90)]
                r.e.touchDown(a,at:1);r.e.touchMove(b,at:1.12);r.e.touchUp(b,at:1.2)
            }
            let w=Trace();gesture(w,-60,false);assertThat(w.keys()==["18/true","37/true","37/false","18/false"])
            w.reset();gesture(w,0,true);assertThat(w.keys()==["91/true","9/true","9/false","91/false"])
            w.e.route(enabled:true,mac:false,singleApp:true,epoch:22,text:true);w.reset();gesture(w,0,true);assertThat(w.keys().isEmpty)
            let m=Trace(mac:true);gesture(m,60,false);assertThat(m.keys()==["91/true","221/true","221/false","91/false"])
            m.reset();gesture(m,0,true);assertThat(m.keys()==["17/true","38/true","38/false","17/false"])
        }
        test("true Ctrl and Command, modifier flags fallback and two-sided shift") {
            let r=Trace(mac:true)
            _=r.e.physical(hid:25,down:true,flags:[17],at:1);_=r.e.physical(hid:25,down:false,flags:[17],at:1.05)
            _=r.e.physical(hid:224,down:false,flags:[],at:1.1)
            assertThat(r.keys()==["17/true","86/true","86/false","17/false"])
            r.reset();_=r.e.physical(hid:227,down:true,flags:[91],at:2)
            _=r.e.physical(hid:25,down:true,flags:[91],at:2.01)
            _=r.e.physical(hid:25,down:false,flags:[91],at:2.1)
            _=r.e.physical(hid:227,down:false,flags:[],at:2.2)
            assertThat(r.keys()==["91/true","86/true","86/false","91/false"])
            r.reset()
            for id in [225,229] { _=r.e.physical(hid:id,down:true,flags:[16],at:3) }
            _=r.e.physical(hid:225,down:false,flags:[16],at:3.1)
            assertThat(r.keys()==["16/true"])
            _=r.e.physical(hid:229,down:false,flags:[],at:3.2);assertThat(r.keys()==["16/true","16/false"])
        }
        test("onscreen modifiers retained across sources; repeat suspended on focus/epoch changes") {
            let r=Trace();r.e.key(17,down:true,source:"latch:17")
            _=r.e.physical(hid:224,down:true,flags:[17],at:1);_=r.e.physical(hid:224,down:false,flags:[],at:1.1)
            r.e.key(37,down:true,source:"arrow",repeatable:true,at:1.2)
            r.e.tick(at:1.55);r.e.tick(at:1.68);r.e.tick(at:2.8)
            r.e.key(37,down:false,source:"arrow");r.e.key(17,down:false,source:"latch:17")
            assertThat(r.keys()==["17/true","37/true","37/true","37/true","37/false","17/false"])
            r.e.route(enabled:true,mac:false,singleApp:true,epoch:9,text:true);r.reset()
            r.e.key(16,down:true,source:"shift");r.e.route(enabled:false,mac:false,singleApp:true,epoch:10,text:true)
            r.e.key(65,down:true,source:"ignored");r.e.committed("ignored");r.e.tick(at:5)
            assertThat(r.messages.count==2 && r.messages.allSatisfy{$0.contains("\"epoch\":9")})
            assertThat(r.messages.last!.contains("\"Release\""));assertThat(!r.e.needsTick)
            r.e.route(enabled:true,mac:false,singleApp:true,epoch:0,text:true);r.e.chord([65]);assertThat(r.messages.count==2)
        }
        test("text capability, Unicode including repeated words, split UTF16 and CRLF/Tab") {
            let r=Trace()
            r.e.route(enabled:true,mac:false,singleApp:false,epoch:0,text:false)
            r.e.committed("不应发送");assertThat(r.messages.isEmpty)
            r.e.route(enabled:true,mac:false,singleApp:false,epoch:0,text:true)
            let long = String(repeating:"🐄",count:260)+"中文"
            let parts=GDeskInputWire.textParts(long)
            let strings=parts.compactMap{ if case let .text(s)=$0 { return s };return nil }
            assertThat(strings.count==3 && strings.joined()==long);assertThat(strings.allSatisfy{$0.utf16.count<=256 && $0.utf8.count<=1024})
            r.e.committed("词词\r\n\t\u{7}\"\\😊")
            assertThat(r.keys()==["13/true","13/false","9/true","9/false"])
            assertThat(r.messages.compactMap{ (r.action($0) as? [String:Any])?["AppText"] as? String } == ["词词","\"\\😊"])
        }
        test("blocked macOS window modifier never leaks naked V; Windows window navigation uses XButton") {
            let m=Trace(mac:true);var warnings=[String]();m.e.hint={warnings.append($0)}
            m.e.route(enabled:true,mac:true,singleApp:true,epoch:4,text:true);m.reset()
            _=m.e.physical(hid:227,down:true,flags:[91],at:1)
            _=m.e.physical(hid:25,down:true,flags:[91],at:1.1)
            _=m.e.physical(hid:25,down:false,flags:[91],at:1.2)
            _=m.e.physical(hid:227,down:false,flags:[],at:1.3)
            assertThat(m.keys().isEmpty && !warnings.isEmpty)
            _=m.e.physical(hid:25,down:true,flags:[],at:2)
            _=m.e.physical(hid:25,down:false,flags:[],at:2.1)
            assertThat(m.keys()==["86/true","86/false"])
            let w=Trace();w.e.route(enabled:true,mac:false,singleApp:true,epoch:4,text:true);w.reset()
            let a=[1:pt(80,50),2:pt(140,50),3:pt(200,50)], b=[1:pt(30,50),2:pt(90,50),3:pt(150,50)]
            w.e.touchDown(a,at:0);w.e.touchMove(b,at:0.1);w.e.touchUp(b,at:0.2)
            assertThat(w.taps(3)==1 && w.keys().isEmpty)
        }
        test("50 in-session target changes, old scope released; next action tagged with new scope") {
            let r=Trace()
            for i in 1...50 {
                r.e.route(enabled:true,mac:true,singleApp:true,epoch:UInt64(i),text:true)
                r.e.chord([9]);let line=r.messages.last!
                let wrapped = (try! JSONSerialization.jsonObject(with:Data(line.utf8))) as! [String:[String:Any]]
                assertThat((wrapped["AppScoped"]!["epoch"] as! NSNumber).intValue==i)
            }
            assertThat(r.messages.filter{$0.contains("\"Release\"")}.count==50)
        }
        test("default fit hint ignores keyboard and resets user zoom without changing the stage") {
            var cam=GDeskCamera()
            let stage=CGSize(width:400,height:800),source=CGSize(width:1200,height:2000)
            cam.configure(stage:stage,source:source)
            assertThat(!cam.needsDefaultFit)
            cam.setBottomOcclusion(260);assertThat(!cam.needsDefaultFit)
            let mid=CGPoint(x:200,y:250)
            cam.pinch(first:mid,now:mid,ratio:2)
            assertThat(cam.needsDefaultFit && cam.zoom>1)
            cam.restoreDefaultFit()
            assertThat(!cam.needsDefaultFit && cam.zoom==1 && cam.bottomOcclusion==260 && cam.stage==stage)
            cam.setBottomOcclusion(0);cam.setLayout(.fillHeight)
            assertThat(cam.needsDefaultFit);cam.restoreDefaultFit();assertThat(!cam.needsDefaultFit)
        }
        test("1:1 uses coded physical pixels and restores selected baseline") {
            var cam=GDeskCamera();cam.setLayout(.pixel)
            let stage=CGSize(width:400,height:800),src=CGSize(width:1920,height:1080)
            cam.configure(stage:stage,source:src,raster:src,pointScale:3)
            assertThat(close(cam.rect.width,640) && close(cam.rect.height,360))
            assertThat(!cam.needsDefaultFit)
            let mid=CGPoint(x:200,y:400);cam.pinch(first:mid,now:mid,ratio:1.5)
            assertThat(cam.needsDefaultFit);cam.restoreDefaultFit()
            assertThat(cam.layout == .pixel && close(cam.rect.width,640) && !cam.needsDefaultFit)
            cam.configure(stage:stage,source:src,raster:CGSize(width:960,height:540),pointScale:3)
            assertThat(close(cam.rect.width,320) && close(cam.rect.height,180))
            cam.setLayout(.fit);assertThat(close(cam.rect.width,400))
        }
        test("aspect cover fills portrait and landscape at uniform scale; fit remains selectable") {
            var cam=GDeskCamera()
            cam.setLayout(.fillHeight)
            let source=CGSize(width:1920,height:1080),stage=CGSize(width:400,height:800)
            cam.configure(stage:stage,source:source)
            assertThat(close(cam.rect.height,800) && cam.rect.width>400)
            assertThat(close(cam.rect.width/cam.rect.height,source.width/source.height))
            assertThat(cam.rect.minX<=0 && cam.rect.maxX>=stage.width && cam.rect.minY<=0.001 && cam.rect.maxY>=stage.height-0.001)
            cam.configure(stage:CGSize(width:800,height:400),source:CGSize(width:1080,height:1920))
            assertThat(close(cam.rect.width,800) && cam.rect.height>400)
            assertThat(close(cam.rect.width/cam.rect.height,1080.0/1920))
            cam.setLayout(.fit);assertThat(cam.zoom==1 && cam.pan == .zero && close(cam.rect.height,400))
        }
        test("relative finger mouse follows both cropped edges without changing normalized click coordinates") {
            let r=Trace()
            r.e.setCanvasLayout(.fillHeight)
            let stage=r.e.camera.stage,source=r.e.camera.source
            func swipe(_ start:CGPoint,_ end:CGPoint,_ t:Double){
                r.e.touchDown([1:start],at:t);r.e.touchMove([1:end],at:t+0.1)
                r.e.touchUp([1:end],at:t+0.12);r.e.tick(at:t+0.14)
            }
            for i in 0..<5 {swipe(pt(20,400),pt(380,400),Double(i))}
            assertThat(close(r.e.cursor.x,1) && r.e.camera.pan.width<0)
            let right=r.e.camera.projected(r.e.cursor)
            assertThat(right.x<=stage.width+0.001 && right.x>=0)
            let mapped=r.e.camera.normalized(right,clamp:true)!
            assertThat(close(mapped.x,r.e.cursor.x) && close(mapped.y,r.e.cursor.y))
            r.e.touchDown([1:pt(180,400)],at:6);r.e.touchUp([1:pt(180,400)],at:6.1)
            let sent=r.arrays("Button").last![2] as! [String:NSNumber]
            assertThat(sent["x"]!.intValue==65535 && sent["y"]!.intValue==32768)
            for i in 0..<6 {swipe(pt(380,400),pt(20,400),Double(i)+7)}
            assertThat(close(r.e.cursor.x,0) && r.e.camera.pan.width>0)
            let left=r.e.camera.projected(r.e.cursor)
            assertThat(left.x >= -0.001 && left.x<=stage.width+0.001)
            assertThat(r.e.camera.source==source && r.e.camera.stage==stage)
            assertThat(r.arrays("Scroll").isEmpty)
        }
        test("direct touch maps exactly to cropped pixels; local pan does not click or warp pointer") {
            let r=Trace(mode:.direct)
            r.e.setCanvasLayout(.fillHeight)
            let rect=r.e.camera.rect,point=pt(380,700)
            let expected=r.e.camera.normalized(point,clamp:false)!
            r.e.touchDown([1:point],at:1);r.e.touchUp([1:point],at:1.1)
            assertThat(r.e.camera.rect==rect)
            let sent=r.arrays("Button").last![2] as! [String:NSNumber],(x,y)=GDeskInputWire.position(expected)
            assertThat(sent["x"]!.intValue==x && sent["y"]!.intValue==y)
            r.reset()
            let cursor=r.e.cursor
            r.e.touchDown([1:pt(50,300),2:pt(100,300)],at:2)
            r.e.touchMove([1:pt(210,300),2:pt(260,300)],at:2.1)
            r.e.touchUp([1:pt(210,300),2:pt(260,300)],at:2.13);r.e.tick(at:2.2)
            assertThat(r.e.camera.pan.width>0 && r.e.cursor==cursor)
            assertThat(r.messages.isEmpty)
        }
        test("default cover trackpad keeps horizontal remote scrolling, manual pinch allows local pan") {
            let r=Trace()
            r.e.setCanvasLayout(.fillHeight)
            let a=[1:pt(50,300),2:pt(100,300)],b=[1:pt(100,300),2:pt(150,300)]
            r.e.touchDown(a,at:1);r.e.touchMove(b,at:1.1);r.e.touchUp(b,at:1.12)
            assertThat(!r.arrays("Scroll").isEmpty && r.e.camera.pan == .zero)
            r.e.hardwarePinch(from:pt(200,400),to:pt(200,400),ratio:1.3)
            assertThat(r.e.camera.userAdjustedZoom)
            r.reset()
            r.e.touchDown(a,at:2);r.e.touchMove(b,at:2.1);r.e.touchUp(b,at:2.12)
            assertThat(r.e.camera.pan.width>0 && r.arrays("Scroll").isEmpty)
        }
        test("direct touch manual zoom never leaks two-finger motion into remote scrolling at the clamped axis") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:402,height:874),source:CGSize(width:1920,height:1080))
            assertThat(!camera.canPan(horizontal:false,mode:.direct))
            camera.pinch(first:pt(200,400),now:pt(200,400),ratio:1.2)
            assertThat(camera.canPan(horizontal:true,mode:.direct) && camera.canPan(horizontal:false,mode:.direct))
            assertThat(!camera.canPan(horizontal:false,mode:.trackpad))
            camera.pinch(first:pt(200,400),now:pt(200,400),ratio:0.5)
            assertThat(!camera.canPan(horizontal:false,mode:.direct))
        }
        test("adaptive portrait cover fills wide host, rotates back to fit and retains direct pan") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:402,height:874),source:CGSize(width:1920,height:1080))
            camera.setLayout(.adaptive)
            assertThat(close(camera.rect.height,874) && camera.rect.width>402)
            assertThat(camera.canPan(horizontal:true,mode:.direct))
            assertThat(!camera.needsDefaultFit)
            camera.configure(stage:CGSize(width:874,height:402),source:CGSize(width:1920,height:1080))
            assertThat(camera.zoom==1)
            camera.configure(stage:CGSize(width:402,height:874),source:CGSize(width:1206,height:2622))
            assertThat(camera.zoom==1 && close(camera.rect.width,402) && close(camera.rect.height,874))
        }
        test("keyboard avoidance uses only actual overlap on a 402x874 phone") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:402,height:874),source:CGSize(width:1920,height:1080))
            let before=camera.rect
            camera.setBottomOcclusion(300)
            assertThat(camera.rect==before)
            camera.setBottomOcclusion(361)
            assertThat(close(camera.rect.maxY,513) && camera.rect.size==before.size)
            assertThat(close(before.minY-camera.rect.minY,before.maxY-513))
            camera.setBottomOcclusion(0)
            assertThat(camera.rect==before)
        }
        test("portrait single app IME keeps already visible input and top text instead of clipping them") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:414,height:900),source:CGSize(width:876,height:1356))
            let before=camera.rect
            camera.setBottomOcclusion(371,keeping:pt(0.5,0.34))
            assertThat(camera.rect==before)
            assertThat(camera.projected(pt(0.5,0.34)).y<camera.visibleBottom)
            camera.setBottomOcclusion(0)
            assertThat(camera.rect==before)
            camera.setBottomOcclusion(371,keeping:pt(0.5,0.9))
            assertThat(camera.rect.minY<before.minY && camera.rect.size==before.size)
            assertThat(camera.projected(pt(0.5,0.9)).y<=camera.visibleBottom)
            camera.setBottomOcclusion(0)
            assertThat(camera.rect==before)
        }
        test("focus must keep the entire desktop visible when it fits above the IME") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:402,height:874),source:CGSize(width:1920,height:1080))
            let before=camera.rect
            camera.setBottomOcclusion(361)
            _=camera.revealInputFocus(CGRect(x:0.1,y:0.1,width:0.1,height:0.1),initial:true)
            assertThat(close(camera.rect.maxY,513) && camera.rect.size==before.size)
            camera.setBottomOcclusion(0)
            assertThat(camera.rect==before)
        }
        test("a broad editor bound keeps ordinary keyboard avoidance without a precise caret") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:400,height:800),source:CGSize(width:800,height:1600))
            camera.setBottomOcclusion(300)
            let fallback=camera.rect
            _=camera.revealInputFocus(CGRect(x:0,y:0.05,width:1,height:0.9),initial:true)
            assertThat(camera.rect==fallback)
        }
        test("remote input focus reveals only hidden bounds and restores prior camera") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:400,height:800),source:CGSize(width:800,height:1600))
            let prior=camera.rect
            camera.setBottomOcclusion(300)
            _=camera.revealInputFocus(CGRect(x:0.1,y:0.1,width:0.3,height:0.1),initial:true)
            assertThat(camera.rect==prior)
            _=camera.revealInputFocus(CGRect(x:0.1,y:0.85,width:0.3,height:0.1),initial:false)
            assertThat(camera.projected(pt(0.4,0.95)).y<=camera.visibleBottom && camera.rect.size==prior.size)
            camera.setBottomOcclusion(0)
            assertThat(camera.rect==prior)
            camera.zoom=2
            let zoomed=camera.rect
            _=camera.revealInputFocus(CGRect(x:0.9,y:0.85,width:0.05,height:0.1),initial:true)
            assertThat(camera.rect != zoomed && camera.zoom==2)
            _=camera.finishFloatingFocus()
            assertThat(camera.rect==zoomed)
        }
        test("full-height single app and landscape image move their bottom to the keyboard without shrinking") {
            for (stage,source) in [(CGSize(width:780,height:402),CGSize(width:1560,height:804)),(CGSize(width:402,height:778),CGSize(width:1206,height:2334))] {
                var camera=GDeskCamera()
                camera.configure(stage:stage,source:source)
                let before=camera.rect
                camera.setBottomOcclusion(220)
                assertThat(close(camera.rect.maxY,stage.height-220) && camera.rect.minY<before.minY && camera.rect.size==before.size)
                camera.setBottomOcclusion(0)
                assertThat(camera.rect==before)
            }
        }
        test("default fit shows the entire desktop; docked keyboard raises it at original scale") {
            let r=Trace()
            let stage=r.e.camera.stage,before=r.e.camera.rect
            assertThat(r.e.camera.layout == .fit && r.e.camera.zoom == 1)
            assertThat(before.minX>=0 && before.maxX<=stage.width && before.minY>=0 && before.maxY<=stage.height)
            r.e.setKeyboardOcclusion(300)
            let after=r.e.camera.rect
            assertThat(after.minY<before.minY && after.maxY<=500.001 && after.minX>=0 && after.maxX<=stage.width)
            assertThat(after.size==before.size && close(after.width/after.height,1920.0/1080) && r.e.camera.stage==stage && r.messages.isEmpty)
            let p=pt(0.8,0.9),projected=r.e.camera.projected(p)
            let actual=r.e.camera.normalized(projected,clamp:false)!
            assertThat(close(actual.x,p.x) && close(actual.y,p.y))
            r.e.setKeyboardOcclusion(0)
            assertThat(r.e.camera.rect==before && r.e.camera.stage==stage)
        }
        test("landscape keyboard raises without scaling, cover follows cropped cursor, and closing restores projection") {
            let r=Trace()
            let stage=CGSize(width:800,height:400)
            r.e.geometry(stage:stage,source:CGSize(width:1920,height:1080))
            let before=r.e.camera.rect
            r.e.setKeyboardOcclusion(220)
            assertThat(r.e.camera.rect.size==before.size && r.e.camera.rect.minY<before.minY && r.e.camera.projected(r.e.cursor).y<=180.001)
            assertThat(r.e.camera.stage==stage && r.messages.isEmpty)
            r.e.setCanvasLayout(.fillHeight)
            for i in 0..<10{
                let a=pt(400,10),b=pt(400,165),t=Double(i)
                r.e.touchDown([1:a],at:t);r.e.touchMove([1:b],at:t+0.1);r.e.touchUp([1:b],at:t+0.12);r.e.tick(at:t+0.15)
            }
            assertThat(close(r.e.cursor.y,1) && r.e.camera.rect.minY<0)
            assertThat(r.e.camera.projected(r.e.cursor).y<=180.001 && r.e.camera.stage==stage)
            r.e.setKeyboardOcclusion(0)
            r.e.setCanvasLayout(.fit)
            assertThat(r.e.camera.rect==before && r.e.camera.stage==stage)
        }
        test("manual zoom preserves the normalized view and accurate clicks across keyboard and quality changes") {
            let r=Trace()
            r.e.hardwarePinch(from:pt(190,380),to:pt(190,380),ratio:2)
            let zoom=r.e.camera.zoom,stage=r.e.camera.stage
            r.e.setKeyboardOcclusion(320)
            assertThat(close(r.e.camera.zoom,zoom) && r.e.camera.stage==stage)
            let expected=pt(0.5,0.5),local=r.e.camera.projected(expected)
            let mapped=r.e.camera.normalized(local,clamp:true)!
            assertThat(close(mapped.x,expected.x) && close(mapped.y,expected.y))
            let pan=r.e.camera.pan
            r.e.geometry(stage:stage,source:CGSize(width:2560,height:1440))
            assertThat(close(r.e.camera.zoom,zoom) && close(r.e.camera.pan.width,pan.width) && close(r.e.camera.pan.height,pan.height))
            r.e.setKeyboardOcclusion(0)
            assertThat(close(r.e.camera.zoom,zoom) && r.e.camera.stage==stage)
        }
        test("compact cursor uses the same logical size across viewport zoom, with a fixed hotspot") {
            var camera=GDeskCamera()
            camera.configure(stage:CGSize(width:402,height:874),source:CGSize(width:1920,height:1080))
            let hotspot=pt(0.5,0.5),visible=CGRect(origin:.zero,size:camera.stage)
            for zoom:CGFloat in [1,2,4,6] {
                camera.zoom=zoom
                let p=camera.projected(hotspot)
                let scale=GDeskCursorGeometry.arrowDirection(at:p,visible:visible)
                assertThat(close(abs(scale.height)*21,16))
                assertThat(close(abs(scale.width),GDeskCursorGeometry.arrowScale))
                assertThat(camera.normalized(p,clamp:true)==hotspot)
                let edge=GDeskCursorGeometry.arrowDirection(at:pt(401,873),visible:visible)
                assertThat(edge.width<0 && edge.height<0)
            }
        }
        print("\(passed) host interaction tests passed (synthetic input traces, not physical-device validation).")
    }
}
#endif
