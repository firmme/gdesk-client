import Foundation
import CoreGraphics

private extension CGPoint {
    static func + (a: Self,b: Self) -> Self { .init(x:a.x+b.x,y:a.y+b.y) }
    static func - (a: Self,b: Self) -> Self { .init(x:a.x-b.x,y:a.y-b.y) }
    static func * (a: Self,b: CGFloat) -> Self { .init(x:a.x*b,y:a.y*b) }
    var length: CGFloat { hypot(x,y) }
    var unitSquare: Self { .init(x:min(1,max(0,x)), y:min(1,max(0,y))) }
}
private func mean(_ points: [Int:CGPoint]) -> CGPoint {
    points.values.reduce(.zero,+) * (1 / CGFloat(max(1,points.count)))
}
private func spread(_ points: [Int:CGPoint]) -> CGFloat {
    let p = Array(points.values); guard p.count >= 2 else { return 0 }
    var sum:CGFloat = 0, n:CGFloat = 0
    for a in p.indices { for b in p.indices where b>a { sum += (p[a]-p[b]).length; n += 1 } }
    return sum/max(1,n)
}

// No UIKit timer or clock in this type. The view feeds touch batches and display-link ticks;
// tests can exercise the exact same state, including cancellation during an epoch change.
final class GDeskInputEngine {
    var send: (String)->Void = { _ in }
    var changed: ()->Void = {}
    var schedule: ()->Void = {}
    var hint: (String)->Void = { _ in }
    var rightClickFeedback: (CGPoint,Bool)->Void = { _,_ in }
    private(set) var camera = GDeskCamera()
    private(set) var cursor = CGPoint(x:0.5,y:0.5)
    private(set) var wire = GDeskInputWire()
    private(set) var enabled = false
    private(set) var mac = false
    private(set) var allowText = false
    private var mode = GDeskPointerMode.trackpad
    private var touches = [Int:CGPoint](), start = [Int:CGPoint]()
    private enum Intent { case one, undecided, horizontal, vertical, pan, pinch, three, consumed }
    private var intent = Intent.consumed
    private var firstTime: Double = 0, lastTime: Double = 0
    private var lastCenter = CGPoint.zero, tapAnchor = CGPoint.zero
    private var baseSpan:CGFloat = 0, lastSpan:CGFloat = 0
    private var directEligible = true, moved = false, drag = false, secondTap = false, twoTap = false
    private enum Shortcut { case keys([Int]), button(Int), desktopOnly }
    private var threeAction: Shortcut? = nil
    private var lastTap: (CGPoint,Double)?
    private var pendingMove = false
    private var wheelRest = CGPoint.zero, velocity = CGPoint.zero, coast = CGPoint.zero
    private var tickTime: Double?
    private var buttonSources = [String:Int](), keySources = [String:Int]()
    private var nextRepeat = [String:Double]()
    private var physicalModifiers = [Int:Set<Int>]()
    private var suppressedModifiers = [String:Int]()

    func route(enabled:Bool, mac:Bool, singleApp:Bool, epoch:UInt64, text:Bool) {
        if self.enabled && (!enabled || wire.singleApp != singleApp || wire.epoch != epoch || self.mac != mac) { release() }
        self.enabled = enabled && (!singleApp || epoch != 0)
        self.mac = mac; wire.singleApp = singleApp; wire.epoch = epoch; allowText = text
    }
    func geometry(stage:CGSize, source:CGSize, raster:CGSize?=nil,pointScale:CGFloat=1) {
        guard camera.stage != stage || camera.source != source || camera.raster != (raster ?? source) || camera.pointScale != pointScale else { return }
        // Do not trust coordinates across rotations or new source geometry.
        let changedProjection = !camera.sameProjection(stage:stage,source:source)
        if changedProjection,(!touches.isEmpty || !buttonSources.isEmpty) { release() }
        camera.configure(stage:stage,source:source,raster:raster,pointScale:pointScale)
        if changedProjection{
            lastTap=nil;coast = .zero
            if mode == .trackpad{camera.reveal(cursor)}
        }
        changed()
    }
    func setCanvasLayout(_ layout:GDeskCanvasLayout){
        guard camera.layout != layout else{return}
        if !touches.isEmpty || !buttonSources.isEmpty{release()}
        camera.setLayout(layout)
        if mode == .trackpad{camera.reveal(cursor)}
        changed()
    }
    func restoreDefaultFit(){
        if !touches.isEmpty || !buttonSources.isEmpty{release()}
        camera.restoreDefaultFit();lastTap=nil;coast = .zero
        changed()
    }
    func setKeyboardOcclusion(_ points:CGFloat,preserveInputAnchor:Bool=false){
        let previous=camera.bottomOcclusion
        camera.setBottomOcclusion(points,keeping:preserveInputAnchor && wire.singleApp && camera.stage.height>camera.stage.width ? cursor:nil)
        if previous != camera.bottomOcclusion{
            // No wire resize. The same projected coordinates are used by Metal and input.
            // Cancel an in-progress gesture across the local coordinate change.
            if !touches.isEmpty || !buttonSources.isEmpty { release() }
            lastTap=nil;coast = .zero
            changed()
        }
    }
    func revealInputFocus(_ focus:CGRect,initial:Bool){
        if camera.revealInputFocus(focus,initial:initial) {
            if !touches.isEmpty || !buttonSources.isEmpty {release()}
            lastTap=nil;coast = .zero
            changed()
        }
    }
    func fallbackInputFocus(){
        if camera.fallbackInputFocus(keeping:wire.singleApp && camera.stage.height>camera.stage.width ? cursor:nil){
            if !touches.isEmpty || !buttonSources.isEmpty {release()}
            lastTap=nil;coast = .zero;changed()
        }
    }
    func finishFloatingFocus(){if camera.finishFloatingFocus(){changed()}}
    func setMode(_ value:GDeskPointerMode) { if value != mode { release(); mode = value } }
    private func action(_ raw:String) {
        guard enabled, let s = wire.scope(raw) else { return }; send(s)
    }
    private func emitMove() {
        guard pendingMove else { return }; pendingMove = false
        let p = wire.point(cursor)
        action(#"{"Move":\#(p)}"#)
    }
    private func move(_ p:CGPoint,follow:Bool=false){
        guard p.x.isFinite,p.y.isFinite else{return}
        let q=p.unitSquare,was=cursor
        let movedView=follow && camera.reveal(q)
        if q != was{cursor=q;pendingMove=true;schedule()}
        if q != was || movedView{changed()}
    }
    private func revealRelativeCursor(){
        if mode == .trackpad,camera.reveal(cursor){changed()}
    }
    private func emitButton(_ b:Int, _ down:Bool) {
        emitMove()
        let p = wire.point(cursor)
        action(#"{"Button":[\#(b),\#(down),\#(p)]}"#)
    }
    func button(_ b:Int, down:Bool, source:String) {
        guard enabled else { return }
        if down {
            guard buttonSources[source] == nil else { return }
            if !buttonSources.values.contains(b) {
                emitButton(b,true)
                if b == 1 {rightClickFeedback(cursor,!source.hasPrefix("mouse:"))}
            }
            buttonSources[source] = b
        } else if let old = buttonSources.removeValue(forKey:source), !buttonSources.values.contains(old) {
            emitButton(old,false)
        }
    }
    private func click(_ b:Int) { button(b,down:true,source:"tap"); button(b,down:false,source:"tap") }
    func hardwareMouse(_ point:CGPoint, clamp:Bool = false) -> Bool {
        guard enabled, let p = camera.normalized(point,clamp:clamp) else { return false }
        coast = .zero; move(p); return true
    }
    // An iPad trackpad pinch is a UIKit transform event, not two touch objects.
    // It manipulates the local image only; no remote Ctrl+wheel is synthesized.
    func hardwarePinch(from previous:CGPoint,to current:CGPoint,ratio:CGFloat) {
        guard enabled, camera.rect.width>0 else { return }
        coast = .zero; wheelRest = .zero
        camera.pinch(first:previous,now:current,ratio:ratio); changed()
    }
    func wheel(dx:CGFloat, dy:CGFloat) {
        guard enabled, dx.isFinite, dy.isFinite else { return }
        // finger right is content left: macOS pixel-wheel and Windows HWHEEL use opposite signs.
        wheelRest.x += mac ? dx : -dx; wheelRest.y += dy
        let unit: CGFloat = mac ? 1 : 30, scale = mac ? 1 : 120
        let x = Int(max(-400,min(400,wheelRest.x/unit))), y = Int(max(-400,min(400,wheelRest.y/unit)))
        wheelRest.x -= CGFloat(x)*unit; wheelRest.y -= CGFloat(y)*unit
        guard x != 0 || y != 0 else { return }
        emitMove()
        let p = wire.point(cursor)
        action(#"{"Scroll":[\#(x*scale),\#(y*scale),\#(p)]}"#)
    }
    func touchDown(_ added:[Int:CGPoint], at t:Double) {
        guard enabled, camera.rect.width > 0, !added.isEmpty else { return }
        if touches.isEmpty {
            firstTime = t; moved = false; secondTap = false; drag = false
            coast = .zero; velocity = .zero; wheelRest = .zero; threeAction = nil
            intent = .one; directEligible = true
        }
        let prior = touches.count
        touches.merge(added) { _,new in new }
        let center = mean(touches)
        if touches.count == 1 {
            directEligible = mode == .trackpad || camera.normalized(center,clamp:false) != nil
            if let (last,up) = lastTap { secondTap = t >= up && t-up <= 0.34 && (center-last).length<=32 }
            lastTap = nil
        } else {
            if drag { button(0,down:false,source:"finger"); drag = false }
            lastTap = nil; secondTap = false
            if touches.count == 2 && prior <= 1 && intent == .one {
                twoTap = directEligible && !moved && t-firstTime<=0.18
                intent = .undecided; tapAnchor = center
                if mode == .direct { directEligible = camera.normalized(center,clamp:false) != nil }
            } else if touches.count == 3 && t-firstTime<=0.18 &&
                        ((prior<=1 && intent == .one && !moved) || (intent == .undecided && twoTap)) {
                intent = .three; twoTap = false
            } else { intent = .consumed; twoTap = false }
        }
        start = touches; lastCenter = center; baseSpan = spread(touches); lastSpan = baseSpan; lastTime = t
    }
    func touchMove(_ updates:[Int:CGPoint], at t:Double) {
        guard enabled, !touches.isEmpty else { return }
        for (id,p) in updates where touches[id] != nil { touches[id] = p }
        let center = mean(touches), d = center-lastCenter, total = center-mean(start)
        let sp = spread(touches)
        switch intent {
        case .one:
            guard directEligible, moved || total.length >= 5 else { return }
            if !moved {
                if mode == .direct, let p = camera.normalized(mean(start),clamp:true) { move(p) }
                if (mode == .direct && t-firstTime>=0.48) || (mode == .trackpad && (secondTap || t-firstTime>=0.48)) {
                    if mode == .trackpad{revealRelativeCursor()}
                    button(0,down:true,source:"finger"); drag = true
                }
            }
            moved = true
            if mode == .direct {
                if drag { if let p=camera.normalized(center,clamp:true){move(p)} }
                else { wheel(dx:d.x,dy:d.y) }
            }else { let r=camera.rect;move(cursor+CGPoint(x:d.x/r.width,y:d.y/r.height),follow:true) }
        case .three:
            guard threeAction == nil else { return }
            let common = total.x < 0 ? -CGFloat(1) : 1
            if abs(total.x)>=42 && abs(total.x)>abs(total.y)*1.6 && abs(baseSpan-sp)<abs(total.x)*0.65 &&
                touches.allSatisfy({ ($0.value.x-(start[$0.key]?.x ?? $0.value.x))*common>=5 }) {
                if wire.singleApp {
                    // The current Windows window host accepts XBUTTON1/2 for history.
                    // Do not send Alt+Left or Cmd+[ here: some hosts filter the modifier
                    // and would deliver a destructive naked arrow/bracket to the document.
                    threeAction = mac ? .desktopOnly : .button(total.x<0 ? 3:4)
                } else { threeAction = .keys(mac ? [91,total.x<0 ? 219:221] : [18,total.x<0 ? 37:39]) }
            } else if baseSpan-sp >= max(20,baseSpan*0.18), baseSpan-sp>total.length*1.6 {
                threeAction = wire.singleApp ? .desktopOnly : .keys(mac ? [17,38] : [91,9])
            }
        case .undecided, .horizontal, .vertical, .pan, .pinch:
            let drift = touches.contains { ($0.value-(start[$0.key] ?? $0.value)).length>7 }
            if drift { twoTap = false }
            if intent == .undecided {
                let stretch = abs(sp-baseSpan), travel = total.length
                if stretch>=12 && stretch>travel*2.4 { intent = .pinch }
                else if travel>=6 && stretch<=travel*1.65 {
                    let horizontal = abs(total.x)>abs(total.y)
                    let canPan = camera.canPan(horizontal:horizontal,mode:mode)
                    intent = canPan ? .pan : (horizontal ? .horizontal:.vertical)
                    if intent != .pan,mode == .direct,let p=camera.normalized(tapAnchor,clamp:false){move(p)}
                } else { return }
                twoTap = false
            }
            switch intent {
            case .pinch:
                if lastSpan>0 { camera.pinch(first:lastCenter,now:center,ratio:sp/lastSpan); changed() }
            case .pan:
                camera.pan.width+=d.x; camera.pan.height+=d.y; camera.constrain(); changed()
            case .horizontal,.vertical:
                guard directEligible else { break }
                let segment = CGPoint(x:intent == .horizontal ? d.x:0,y:intent == .vertical ? d.y:0)
                wheel(dx:segment.x,dy:segment.y)
                let dt = t-lastTime
                if dt>0.001 && dt<0.12 && segment != .zero {
                    let v = segment*(1/CGFloat(dt)); velocity = velocity*0.45 + v*0.55
                    velocity.x = min(2500,max(-2500,velocity.x)); velocity.y = min(2500,max(-2500,velocity.y))
                }
            default: break
            }
        case .consumed:
            if twoTap && touches.contains(where: { ($0.value-(start[$0.key] ?? $0.value)).length>7 }) { twoTap=false }
            return
        }
        // Ignore stationary observations at lift; they are not velocity samples.
        if d != .zero || sp != lastSpan { lastTime = t; lastCenter = center; lastSpan = sp }
    }
    func touchUp(_ ended:[Int:CGPoint], at t:Double) {
        guard !touches.isEmpty else { return }
        touchMove(ended,at:t)
        let old = intent
        if old == .one && directEligible {
            if drag { button(0,down:false,source:"finger") }
            else if !moved {
                if mode == .direct, let p = camera.normalized(lastCenter,clamp:false) { move(p) }
                if mode == .trackpad{revealRelativeCursor()}
                let isHold = !secondTap && t-firstTime>=0.48
                click(isHold ? 1:0)
                lastTap = isHold || secondTap ? nil : (lastCenter,t)
            }
        } else if old == .three, let shortcut = threeAction {
            switch shortcut {
            case .keys(let keys): chord(keys)
            case .button(let b): click(b)
            case .desktopOnly: hint("此被控端的单应用模式不支持该手势，可切到完整桌面。")
            }
            threeAction = nil
        }
        else if (old == .horizontal || old == .vertical) && t-lastTime<0.085 && velocity.length>120 {
            coast = velocity; tickTime = t; schedule()
        }
        if old == .consumed && twoTap && ended.contains(where: { ($0.value-(start[$0.key] ?? $0.value)).length>7 }) { twoTap = false }
        for id in ended.keys { touches.removeValue(forKey:id) }
        if touches.isEmpty {
            if twoTap && t-firstTime<=0.29 && directEligible {
                if mode == .direct, let p = camera.normalized(tapAnchor,clamp:false) { move(p) }
                if mode == .trackpad{revealRelativeCursor()}
                click(1)
            }
            twoTap = false; start.removeAll()
        } else if old == .undecided { start = touches }
        intent = .consumed; drag = false
    }
    // Mirror the active public host contract only where it would turn a rejected
    // chord into *different* input. Full-desktop keys are always sent unchanged.
    func allowsKey(_ vk:Int)->Bool {
        guard wire.singleApp else { return true }
        if mac {
            switch vk { case 8,9,13,16,27,32...40,46,48...57,65...90,186...192,219...222: return true; default:return false }
        }
        return !([18,91,92,95,164,165,44].contains(vk) || (166...183).contains(vk))
    }
    func unsupportedKeyHint() { hint("此组合键需完整桌面；没有向远端单独发送字母或方向键。") }
    func key(_ key:Int, down:Bool, source:String, repeatable:Bool = false, at t:Double = 0) {
        guard enabled, (1...255).contains(key) else { return }
        if !down { suppressedModifiers.removeValue(forKey:source) }
        if down {
            if !allowsKey(key) {
                if [16,17,18,91].contains(key) { suppressedModifiers[source]=key }
                return
            }
            if !suppressedModifiers.isEmpty { unsupportedKeyHint(); return }
            guard keySources[source] == nil else { return }
            if !keySources.values.contains(key) { emitKey(key,true) }
            keySources[source] = key
            if repeatable && GDeskInputWire.repeats(key) { nextRepeat[source] = t+0.46; schedule() }
        } else {
            nextRepeat.removeValue(forKey:source)
            if let old = keySources.removeValue(forKey:source), !keySources.values.contains(old) { emitKey(old,false) }
        }
    }
    // Some iPadOS input sources report modifier flags on a letter without an
    // individual modifier press. Reconcile both representations without remapping
    // Command to Control or releasing a modifier latched by the on-screen keyboard.
    @discardableResult func physical(hid:Int, down:Bool, flags:Set<Int>, at t:Double) -> Bool {
        guard enabled, let vk = GDeskInputWire.virtualKey(hid:hid,mac:mac) else { return false }
        let mods = [16,17,18,91]
        for m in mods {
            let desired:Bool
            if m == vk {
                if down { physicalModifiers[m,default:[]].insert(hid) }
                else { physicalModifiers[m]?.remove(hid) }
                desired = physicalModifiers[m]?.isEmpty == false
            } else {
                desired = flags.contains(m)
                if !desired { physicalModifiers.removeValue(forKey:m) }
            }
            key(m,down:desired,source:"physical-mod:\(m)")
        }
        if !mods.contains(vk) { key(vk,down:down,source:"hid:\(hid)",repeatable:true,at:t) }
        return true
    }
    private func emitKey(_ k:Int,_ down:Bool) { action(#"{"Key":[\#(k),\#(down)]}"#) }
    func chord(_ keys:[Int]) {
        guard enabled else { return }
        guard keys.allSatisfy(allowsKey), suppressedModifiers.isEmpty else { unsupportedKeyHint(); return }
        for k in keys { key(k,down:true,source:"chord:\(k)") }
        for k in keys.reversed() { key(k,down:false,source:"chord:\(k)") }
    }
    func committed(_ s:String) {
        guard enabled, allowText else { return }
        for p in GDeskInputWire.textParts(s) {
            switch p {
            case .text(let v): if let j = GDeskInputWire.string(v) { action(#"{"AppText":\#(j)}"#) }
            case .key(let k): chord([k])
            }
        }
    }
    var needsTick: Bool { pendingMove || coast != .zero || !nextRepeat.isEmpty }
    func tick(at t:Double) {
        emitMove()
        if coast != .zero {
            let elapsed = max(0,t-(tickTime ?? t))
            if elapsed>0.1 { coast = .zero }
            else {
                wheel(dx:coast.x*CGFloat(elapsed),dy:coast.y*CGFloat(elapsed))
                coast = coast*CGFloat(exp(-7.5*elapsed))
                if coast.length<35 { coast = .zero }
            }
        }
        tickTime = t
        // The host sees true key-down, repeated-down and a single final key-up.
        // Do not enqueue missed repeats when main-thread scheduling resumes.
        for (id,time) in nextRepeat where t>=time {
            if let k = keySources[id] {
                if suppressedModifiers.isEmpty { emitKey(k,true) }
                nextRepeat[id] = t+0.045
            }
            else { nextRepeat.removeValue(forKey:id) }
        }
    }
    func release() {
        pendingMove = false
        if enabled { action(#""Release""#) }
        buttonSources.removeAll(); keySources.removeAll(); nextRepeat.removeAll(); physicalModifiers.removeAll(); suppressedModifiers.removeAll()
        touches.removeAll(); start.removeAll(); drag = false; moved = false; twoTap = false
        secondTap = false; lastTap = nil; threeAction = nil; coast = .zero; velocity = .zero
        wheelRest = .zero; tickTime = nil; intent = .consumed
    }
}
