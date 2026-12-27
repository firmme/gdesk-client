#if canImport(UIKit)
import UIKit
import SwiftUI
import QuartzCore

@MainActor final class GDeskInteractionController: ObservableObject {
    enum KeyboardKind: String { case system, computer, external }
    @Published var pointerMode: GDeskPointerMode = .trackpad {
        didSet { engine.setMode(pointerMode); surface?.setNeedsDisplay() }
    }
    @Published private(set) var canvasLayout=GDeskCanvasLayout.fit
    @Published private(set) var needsDefaultFit=false
    @Published private(set) var capsLocked=false
    private var capsInjected=Set<String>(),capsSuppressed=Set<String>()
    @Published private(set) var cameraPresentation=GDeskCameraPresentation(stage:.zero,source:.zero,rect:.zero)
    // These remain convenient for existing callers; use the atomic presentation
    // for native-sized Metal cropping rather than transform a rasterized view.
    var zoom:CGFloat{engine.camera.zoom}
    var pan:CGSize{engine.camera.pan}
    private var systemKeyboardOcclusion:CGFloat=0,computerKeyboardOcclusion:CGFloat=0
    private var focusedRect:CGRect?
    private var focusGeneration:UInt64?
    var queryInputFocus:()->Void = {}
    private var cameraPublishQueued=false
    @Published var kind = KeyboardKind.system
    @Published private(set) var showing = false
    @Published var choosing = false
    @Published var floating = false
    @Published var page = 0
    @Published private(set) var modifiers = Set<Int>()
    @Published private(set) var inputHint = ""
    private var hintRevision:UInt64=0
    private var tapWork: DispatchWorkItem?
    fileprivate weak var surface: GDeskInputView?
    let engine = GDeskInputEngine()

    init(layout:GDeskCanvasLayout = .fit) {
        canvasLayout=layout
        engine.setCanvasLayout(layout)
        engine.changed = { [weak self] in
            guard let self else { return }
            // Cursor movement redraws only the transparent surface, not the session view.
            self.surface?.setNeedsDisplay()
            // Geometry changes can originate from UIView.layoutSubviews or
            // SwiftUI preference updates. Publish on the next main-loop turn,
            // coalescing any burst into the latest complete camera rectangle.
            self.scheduleCameraPresentation()
        }
        engine.hint = { [weak self] message in
            guard let self else { return }; self.hintRevision &+= 1
            let revision=self.hintRevision
            if self.inputHint != message { self.inputHint=message; UIAccessibility.post(notification:.announcement,argument:message) }
            DispatchQueue.main.asyncAfter(deadline:.now()+2.4) { [weak self] in
                if self?.hintRevision==revision { self?.inputHint="" }
            }
        }
        engine.schedule = { [weak self] in self?.surface?.wakeDisplayLink() }
        engine.rightClickFeedback = { [weak self] point,touch in
            self?.surface?.showRightClick(point,touch:touch)
        }
    }
    private func scheduleCameraPresentation(){
        guard !cameraPublishQueued else{return}
        cameraPublishQueued=true
        DispatchQueue.main.async{[weak self] in
            guard let self else{return}
            self.cameraPublishQueued=false
            let latest=self.engine.camera.presentation
            if self.cameraPresentation != latest{self.cameraPresentation=latest}
            let reset=self.engine.camera.needsDefaultFit
            if self.needsDefaultFit != reset{self.needsDefaultFit=reset}
        }
    }
    var isMac: Bool { engine.mac }
    func setCanvasLayout(_ layout:GDeskCanvasLayout){
        if canvasLayout != layout{canvasLayout=layout;engine.setCanvasLayout(layout)}
    }
    func restoreDefaultFit(){
        if canvasLayout != .pixel {canvasLayout = .fit}
        engine.restoreDefaultFit()
    }
    func setSystemKeyboardOcclusion(_ height:CGFloat){
        let value=height.isFinite ? max(0,height):0
        if systemKeyboardOcclusion != value{
            systemKeyboardOcclusion=value;updateKeyboardOcclusion()
            if value>0 {queryInputFocus()} else {focusedRect=nil;focusGeneration=nil}
        }
    }
    func setComputerKeyboardOcclusion(_ height:CGFloat){
        let value=height.isFinite ? max(0,height):0
        if computerKeyboardOcclusion != value{
            computerKeyboardOcclusion=value;updateKeyboardOcclusion()
        }
    }
    fileprivate func updateKeyboardOcclusion(){
        let before=engine.camera.rect
        let oldHeight=engine.camera.bottomOcclusion
        engine.setKeyboardOcclusion(max(systemKeyboardOcclusion,computerKeyboardOcclusion),preserveInputAnchor:systemKeyboardOcclusion>0)
        if oldHeight != engine.camera.bottomOcclusion{
            if systemKeyboardOcclusion>0,let rect=focusedRect{
                engine.revealInputFocus(rect,initial:true)
            }
            let c=engine.camera
            DeskQATrace.event("layout stage=\(c.stage) before=\(before) after=\(c.rect) keyboardTop=\(c.visibleBottom)")
        }
    }
    func applyInputFocus(_ focus:DeskInputFocus?) {
        guard showing,kind == .system,let focus else{return}
        guard let rect=focus.rect else {
            if focusedRect != nil {focusedRect=nil;focusGeneration=nil;engine.fallbackInputFocus()}
            return
        }
        let initial=focusedRect == nil || focusGeneration != focus.generation
        if !initial && focusedRect==rect{return}
        focusGeneration=focus.generation;focusedRect=rect
        let before=engine.camera.rect
        engine.revealInputFocus(rect,initial:initial)
        DeskQATrace.event("focus-follow rect=\(rect) before=\(before) after=\(engine.camera.rect) keyboardTop=\(engine.camera.visibleBottom)")
    }
    func clearInputFocus(){focusedRect=nil;focusGeneration=nil;engine.finishFloatingFocus()}
    func releaseAll() {
        tapWork?.cancel(); tapWork = nil
        engine.release(); capsInjected.removeAll();capsSuppressed.removeAll(); if !modifiers.isEmpty { modifiers.removeAll() }
        surface?.releaseLocalInput()
    }
    fileprivate func releaseTransientRemoteKeys(){
        engine.release();capsInjected.removeAll();capsSuppressed.removeAll()
        if !modifiers.isEmpty {modifiers.removeAll()}
    }
    fileprivate func clearLocalStateForRouteChange() {
        tapWork?.cancel(); tapWork=nil
        if !modifiers.isEmpty { modifiers.removeAll() }
        capsInjected.removeAll();capsSuppressed.removeAll();capsLocked=false
        surface?.releaseLocalInput()
    }
    func closeKeyboard() {
        releaseAll(); showing = false
        if isMac{capsLocked=false}
        setSystemKeyboardOcclusion(0);setComputerKeyboardOcclusion(0)
        surface?.cancelSystemKeyboardRequest()
        surface?.focusAsNeeded()
    }
    func choose(_ keyboard:KeyboardKind) {
        DeskQATrace.event("choose \(keyboard.rawValue) enabled=\(engine.enabled) text=\(engine.allowText) surface=\(surface != nil)")
        releaseAll(); kind = keyboard; showing = true; choosing = false
        if kind != .system{setSystemKeyboardOcclusion(0)}
        if kind != .computer{setComputerKeyboardOcclusion(0)}
        if keyboard == .system {surface?.requestSystemKeyboard()}
        else {surface?.cancelSystemKeyboardRequest();surface?.focusAsNeeded()}
    }
    func toolbarTap() {
        DeskQATrace.event("toolbar tap enabled=\(engine.enabled) text=\(engine.allowText) showing=\(showing) kind=\(kind.rawValue)")
        guard !choosing else{return}
        if tapWork != nil {
            tapWork?.cancel(); tapWork = nil
            openMenu(); return
        }
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }; self.tapWork = nil
            if self.showing && self.kind == .system && self.surface?.systemKeyboardUnavailable == true {
                self.surface?.requestSystemKeyboard()
            } else if self.showing { self.closeKeyboard() }
            else if self.kind == .system && !self.engine.allowText { self.openMenu() }
            else { self.choose(self.kind) }
        }
        tapWork = work
        DispatchQueue.main.asyncAfter(deadline:.now()+0.27,execute:work)
    }
    func openMenu() { DeskQATrace.event("keyboard menu enabled=\(engine.enabled) text=\(engine.allowText)");tapWork?.cancel(); tapWork = nil; releaseAll(); surface?.cancelSystemKeyboardRequest(); choosing = true }
    func toggleCaps(){
        guard engine.enabled else{return}
        // Mac's remote key table has no reliable Caps Lock toggle. Mirror the
        // Android keyboard: invert Shift for letters, not punctuation/shortcuts.
        if !isMac{
            guard engine.allowsKey(20) else{engine.unsupportedKeyHint();return}
            engine.chord([20])
        }
        capsLocked.toggle()
    }
    func beginComputerKey(_ vk:Int,source:String,at t:Double){
        if isMac && capsLocked && (65...90).contains(vk)
            && modifiers.isDisjoint(with:[17,18,91]){
            if modifiers.contains(16){
                if capsSuppressed.isEmpty{engine.key(16,down:false,source:"latch:16")}
                capsSuppressed.insert(source)
            }else{
                engine.key(16,down:true,source:source+":caps");capsInjected.insert(source)
            }
        }
        engine.key(vk,down:true,source:source,repeatable:true,at:t)
    }
    func endComputerKey(_ vk:Int,source:String){
        engine.key(vk,down:false,source:source)
        if capsInjected.remove(source) != nil{engine.key(16,down:false,source:source+":caps")}
        if capsSuppressed.remove(source) != nil && capsSuppressed.isEmpty && modifiers.contains(16){
            engine.key(16,down:true,source:"latch:16")
        }
    }
    func toggleModifier(_ vk:Int) {
        guard engine.enabled else { return }
        guard engine.allowsKey(vk) else { engine.unsupportedKeyHint(); return }
        let on = !modifiers.contains(vk)
        if on { modifiers.insert(vk) } else { modifiers.remove(vk) }
        engine.key(vk,down:on,source:"latch:\(vk)")
    }
    fileprivate func nativeResigned() {
        guard showing, kind == .system, !choosing else { return }
        showing = false; engine.release(); if !modifiers.isEmpty { modifiers.removeAll() }
    }
    fileprivate func setSurface(_ view:GDeskInputView?) { surface = view }
}

struct GDeskInteractionSurface: UIViewRepresentable {
    @ObservedObject var controller: GDeskInteractionController
    let videoPixels: CGSize
    var codedPixels:CGSize?=nil
    let hostIsMac: Bool
    let enabled: Bool
    let singleApp: Bool
    let epoch: UInt64
    let textInput: Bool
    // Presentation permission is independent of transient drawable/input geometry.
    var keyboardAllowed:Bool?=nil
    var remoteCursor:DeskRemoteCursor = .arrow
    var nativeCursor:Bool = false
    let send: (String)->Void
    func makeUIView(context:Context) -> GDeskInputView {
        let view = GDeskInputView(controller:controller)
        controller.setSurface(view)
        return view
    }
    func updateUIView(_ v:GDeskInputView, context:Context) {
        v.route(source:videoPixels,coded:codedPixels,mac:hostIsMac,enabled:enabled,singleApp:singleApp,epoch:epoch,text:textInput,keyboardAllowed:keyboardAllowed ?? textInput,send:send)
        v.setRemoteCursor(remoteCursor,native:nativeCursor)
    }
    static func dismantleUIView(_ v:GDeskInputView, coordinator:()) { v.teardown() }
}

@MainActor final class GDeskInputView:UIView, UIGestureRecognizerDelegate {
    private weak var controller:GDeskInteractionController?
    private var engine:GDeskInputEngine? { controller?.engine }
    private let ime = GDeskIMEView()
    private var framePixels = CGSize.zero
    private var codedFramePixels:CGSize?
    private var remoteCursor:DeskRemoteCursor = .arrow
    private var nativeCursor=false
    func setRemoteCursor(_ shape:DeskRemoteCursor,native:Bool){
        guard remoteCursor != shape || nativeCursor != native else{return}
        remoteCursor=shape;nativeCursor=native;setNeedsDisplay()
    }
    private var link:CADisplayLink?
    private var rightClickRipple:CAShapeLayer?
    private let rightClickHaptic=UIImpactFeedbackGenerator(style:.light)
    private var registered = [ObjectIdentifier:Int](), nextID = 1
    private var mouseMask:UInt = 0
    private var lastWheel = CGPoint.zero, lastTrackpadAnchor = CGPoint.zero
    private var routeEnabled = false, attached = false, suppressBlur = false
    private var routeKeyboardAllowed=false
    private var removing = false, focusPending = false
    private var keyboardVisible = false, keyboardRevision = 0
    private var keyboardEndFrame:CGRect?
    private var keyboardRequest:UUID?
    var systemKeyboardUnavailable:Bool{!keyboardVisible || !ime.isFirstResponder}

    init(controller:GDeskInteractionController) {
        self.controller = controller
        super.init(frame:.zero)
        isOpaque = false; backgroundColor = .clear; isMultipleTouchEnabled = true
        isAccessibilityElement = true; accessibilityLabel = "远程画面"
        accessibilityTraits = [.allowsDirectInteraction]
        // An actual, focusable text input keeps candidate management in the system IME.
        // Its text/caret/selection are not UI: only completed text is transmitted.
        ime.frame = CGRect(x:0,y:0,width:1,height:1); addSubview(ime)
        ime.onText = { [weak self] in self?.engine?.committed($0) }
        ime.onBackspace = { [weak self] in self?.engine?.chord([8]) }
        ime.onResign = { [weak self] in
            guard let self else{return}
            self.keyboardEndFrame=nil
            self.controller?.setSystemKeyboardOcclusion(0)
            guard !self.suppressBlur, !self.removing else { return }
            if self.keyboardRequest != nil {self.deferFocus();return}
            self.controller?.nativeResigned()
        }
        let hover = UIHoverGestureRecognizer(target:self,action:#selector(hovered(_:)))
        addGestureRecognizer(hover)
        let wheel = UIPanGestureRecognizer(target:self,action:#selector(scrolled(_:)))
        wheel.allowedTouchTypes = []; wheel.allowedScrollTypesMask = .all
        wheel.cancelsTouchesInView = false; wheel.delegate = self; addGestureRecognizer(wheel)
        // With native indirect events enabled, physical trackpad pinch arrives as
        // .transform with zero UITouches. Direct touchscreen gestures stay in the
        // state machine below; never synthesize a second gesture from those touches.
        let pinch=UIPinchGestureRecognizer(target:self,action:#selector(trackpadPinched(_:)))
        pinch.allowedTouchTypes=[]; pinch.cancelsTouchesInView=false; pinch.delegate=self
        addGestureRecognizer(pinch)
        let n = NotificationCenter.default
        n.addObserver(self,selector:#selector(becameInactive),name:UIApplication.willResignActiveNotification,object:nil)
        n.addObserver(self,selector:#selector(becameActive),name:UIApplication.didBecomeActiveNotification,object:nil)
        n.addObserver(self,selector:#selector(keyboardShown(_:)),name:UIResponder.keyboardWillShowNotification,object:nil)
        n.addObserver(self,selector:#selector(keyboardFrameChanged(_:)),name:UIResponder.keyboardWillChangeFrameNotification,object:nil)
        n.addObserver(self,selector:#selector(keyboardHidden),name:UIResponder.keyboardDidHideNotification,object:nil)
    }
    required init?(coder:NSCoder) { nil }
    override var canBecomeFirstResponder:Bool { true }

    func route(source:CGSize,coded:CGSize?=nil,mac:Bool,enabled:Bool,singleApp:Bool,epoch:UInt64,text:Bool,keyboardAllowed:Bool,send:@escaping (String)->Void) {
        guard let engine else { return }
        let active = window?.windowScene?.activationState == .foregroundActive && controller?.choosing == false
        if engine.enabled != (enabled && active) || engine.allowText != text {
            DeskQATrace.event("route enabled=\(enabled) active=\(active) text=\(text) epoch=\(epoch) single=\(singleApp)")
        }
        let changedSession = engine.wire.singleApp != singleApp || engine.wire.epoch != epoch
        let losingKeyboard = routeKeyboardAllowed && !keyboardAllowed
        if changedSession || losingKeyboard {
            controller?.clearLocalStateForRouteChange(); ime.clearDraft()
            cancelSystemKeyboardRequest()
            if ime.isFirstResponder { suppressBlur=true; _=ime.resignFirstResponder(); suppressBlur=false }
        } else if engine.enabled && !enabled {
            // A one-frame camera/drawable mismatch is not loss of the active
            // remote session. Release remote keys without touching UIKit focus
            // or its marked composition, which would otherwise trigger a loop.
            controller?.releaseTransientRemoteKeys()
        }
        routeKeyboardAllowed=keyboardAllowed
        // Release the OLD scope before replacing its command sink.
        engine.route(enabled:enabled && active,mac:mac,singleApp:singleApp,epoch:epoch,text:text)
        engine.send = send
        routeEnabled = enabled
        if framePixels != source || codedFramePixels != coded { framePixels = source;codedFramePixels=coded;setNeedsLayout() }
        if !keyboardAllowed { ime.clearDraft() }
        deferFocus()
    }
    private func deferFocus() {
        guard !focusPending, !removing else { return }; focusPending = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }; self.focusPending = false
            if !self.removing { self.focusAsNeeded() }
        }
    }
    // A menu dismissal, hardware keyboard disconnect or transient camera update
    // may leave UITextView focused without a software input view. A deliberate
    // request is retried for a bounded interval, never stealing another text field.
    func cancelSystemKeyboardRequest(){keyboardRequest=nil}
    func requestSystemKeyboard(){
        DeskQATrace.event("request system enabled=\(engine?.enabled ?? false) text=\(engine?.allowText ?? false) keyWindow=\(window?.isKeyWindow ?? false)")
        let request=UUID()
        keyboardRequest=request;keyboardRevision+=1
        focusAsNeeded()
        for (delay,refresh) in [(0.12,false),(0.35,true),(0.8,false)] {
            DispatchQueue.main.asyncAfter(deadline:.now()+delay){[weak self] in
                guard let self,self.keyboardRequest==request,
                      self.controller?.showing==true,self.controller?.kind == .system,
                      self.controller?.choosing==false,!self.removing else{return}
                self.focusAsNeeded()
                if refresh && self.systemKeyboardUnavailable && self.ime.isFirstResponder
                    && self.ime.markedTextRange==nil && (self.ime.text ?? "").isEmpty {
                    // Rebind after the OS removes a hardware input provider.
                    self.suppressBlur=true
                    _=self.ime.resignFirstResponder()
                    self.suppressBlur=false
                    self.focusAsNeeded()
                    self.ime.reloadInputViews()
                }
                if delay>=0.8 {self.keyboardRequest=nil}
            }
        }
    }
    func focusAsNeeded() {
        guard !removing, window?.windowScene?.activationState == .foregroundActive,
              let c = controller, !c.choosing else { return }
        if c.showing && c.kind == .system && routeKeyboardAllowed && engine?.allowText == true {
            if !ime.isFirstResponder {
                guard !otherTextEntryIsActive() else { DeskQATrace.event("focus blocked by text entry");return }
                ime.beginDraft(); let focused=ime.becomeFirstResponder()
                DeskQATrace.event("focus become=\(focused) first=\(ime.isFirstResponder) key=\(window?.isKeyWindow ?? false)")
            }
        } else {
            if ime.isFirstResponder {
                suppressBlur = true; _ = ime.resignFirstResponder(); suppressBlur = false
            }
            if engine?.enabled == true && !isFirstResponder && !otherTextEntryIsActive() { _ = becomeFirstResponder() }
        }
    }
    // A search field, alert or app switcher elsewhere in the session owns its own keyboard.
    private func otherTextEntryIsActive() -> Bool {
        guard let win = window else { return false }
        func active(_ v:UIView)->Bool {
            if v !== self && v !== ime && v.isFirstResponder && v is UITextInput { return true }
            return v.subviews.contains(where:active)
        }
        return active(win)
    }
    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil {
            if attached { becameInactive() }; attached = false
        } else { attached = true; becameActive() }
    }
    override func layoutSubviews() {
        super.layoutSubviews()
        engine?.geometry(stage:bounds.size,source:framePixels,raster:codedFramePixels,pointScale:window?.screen.scale ?? contentScaleFactor)
        controller?.updateKeyboardOcclusion()
        updateSystemKeyboardCoverage()
    }
    @objc private func becameInactive() {
        cancelSystemKeyboardRequest()
        controller?.releaseAll()
        if let e = engine { e.route(enabled:false,mac:e.mac,singleApp:e.wire.singleApp,epoch:e.wire.epoch,text:e.allowText) }
        ime.clearDraft()
    }
    @objc private func becameActive() {
        guard let e = engine, window != nil else { return }
        e.route(enabled:routeEnabled && controller?.choosing == false,mac:e.mac,singleApp:e.wire.singleApp,epoch:e.wire.epoch,text:e.allowText)
        deferFocus()
    }
    @objc private func keyboardShown(_ note:Notification) {
        if ime.isFirstResponder{
            DeskQATrace.event("keyboard will show")
            keyboardFrameChanged(note)
        }
    }
    @objc private func keyboardFrameChanged(_ note:Notification){
        guard ime.isFirstResponder,let frame=(note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? NSValue)?.cgRectValue else{return}
        keyboardEndFrame=frame
        if frame.height>60 {
            keyboardVisible=true;keyboardRevision+=1
            cancelSystemKeyboardRequest()
        }
        DeskQATrace.event("keyboard frame h=\(frame.height) y=\(frame.minY)")
        updateSystemKeyboardCoverage()
    }
    private func updateSystemKeyboardCoverage(){
        guard ime.isFirstResponder,let window,let scene=window.windowScene,let frame=keyboardEndFrame else{return}
        // Keyboard's frame is in screen coordinates. Use the owning window/scene,
        // then intersect the actual stable interaction view. Floating/split iPad
        // keyboards do not count as a full-width bottom overlay.
        let local=convert(window.convert(frame,from:scene.screen.coordinateSpace),from:window)
        let overlap=bounds.intersection(local)
        let docked = !overlap.isNull && !overlap.isEmpty &&
            overlap.width>=bounds.width*0.8 && overlap.maxY>=bounds.maxY-2
        controller?.setSystemKeyboardOcclusion(docked ? overlap.height:0)
    }
    @objc private func keyboardHidden() {
        DeskQATrace.event("keyboard hidden first=\(ime.isFirstResponder) requested=\(keyboardRequest != nil)")
        keyboardEndFrame=nil
        controller?.setSystemKeyboardOcclusion(0)
        guard keyboardVisible else { return }
        keyboardVisible = false; keyboardRevision+=1
        let generation = keyboardRevision
        // A rotation can deliver hide/show in succession. Only a sustained dismissal
        // of OUR actually displayed keyboard counts as user closing it.
        DispatchQueue.main.asyncAfter(deadline:.now()+0.35) { [weak self] in
            guard let self, self.keyboardRevision==generation, !self.keyboardVisible,
                  self.ime.isFirstResponder, self.controller?.kind == .system,
                  !self.removing, self.controller?.choosing == false,
                  self.keyboardRequest==nil else { return }
            self.controller?.closeKeyboard()
        }
    }
    func teardown() {
        removing = true; cancelSystemKeyboardRequest(); controller?.releaseAll();controller?.setSystemKeyboardOcclusion(0);routeEnabled = false
        link?.invalidate(); link = nil
        NotificationCenter.default.removeObserver(self)
        controller?.setSurface(nil); engine?.send = { _ in }; controller = nil
    }
    func releaseLocalInput() {
        rightClickRipple?.removeFromSuperlayer(); rightClickRipple=nil
        registered.removeAll(); mouseMask = 0; ime.clearDraft()
        link?.invalidate(); link = nil; setNeedsDisplay()
    }
    fileprivate func showRightClick(_ point:CGPoint,touch:Bool){
        guard let engine,engine.enabled,window != nil else{return}
        if touch {rightClickHaptic.impactOccurred()}
        let center=engine.camera.projected(point)
        guard bounds.contains(center),center.y<=engine.camera.visibleBottom else{return}
        rightClickRipple?.removeFromSuperlayer()
        let circle=CAShapeLayer(),radius:CGFloat=9
        circle.bounds=CGRect(x:0,y:0,width:radius*2,height:radius*2)
        circle.position=center
        circle.path=UIBezierPath(ovalIn:circle.bounds).cgPath
        circle.fillColor=UIColor.clear.cgColor
        circle.strokeColor=UIColor(red:0.45,green:0.72,blue:1,alpha:1).cgColor
        circle.lineWidth=2
        circle.shadowColor=UIColor.black.cgColor;circle.shadowRadius=1.5
        circle.shadowOpacity=0.75;circle.shadowOffset = .zero
        circle.opacity=0
        layer.addSublayer(circle);rightClickRipple=circle
        let fade=CABasicAnimation(keyPath:"opacity");fade.fromValue=1;fade.toValue=0
        let expand=CABasicAnimation(keyPath:"transform.scale");expand.fromValue=1;expand.toValue=3
        let reduced=UIAccessibility.isReduceMotionEnabled
        let animation=CAAnimationGroup()
        animation.animations=reduced ? [fade]:[fade,expand]
        animation.duration=reduced ? 0.20:0.38
        animation.timingFunction=CAMediaTimingFunction(name:.easeOut)
        CATransaction.begin()
        CATransaction.setCompletionBlock{[weak self,weak circle] in
            circle?.removeFromSuperlayer()
            if self?.rightClickRipple === circle {self?.rightClickRipple=nil}
        }
        circle.add(animation,forKey:"right-click")
        CATransaction.commit()
    }
    func wakeDisplayLink() {
        guard window != nil else { return }
        if let link { link.isPaused=false; return }
        let display = CADisplayLink(target:GDeskTickForwarder(self),selector:#selector(GDeskTickForwarder.step(_:)))
        display.preferredFrameRateRange = CAFrameRateRange(minimum:30,maximum:120,preferred:120)
        display.add(to:.main,forMode:.common); link = display
    }
    fileprivate func tick(_ display:CADisplayLink) {
        guard let engine, window != nil, engine.enabled else { link?.invalidate(); link=nil; return }
        engine.tick(at:display.timestamp)
        if !engine.needsTick { display.isPaused=true }
    }
    override func draw(_ rect:CGRect) {
        guard let e = engine,e.enabled,controller?.pointerMode == .trackpad,!nativeCursor,remoteCursor != .hidden,let ctx = UIGraphicsGetCurrentContext() else { return }
        let r = e.camera.rect; guard r.width>0 else { return }
        let point=e.camera.projected(e.cursor),x=point.x,y=point.y
        ctx.saveGState(); defer { ctx.restoreGState() }
        ctx.translateBy(x:x,y:y)
        if remoteCursor == .text || remoteCursor == .crosshair {
            let scale=GDeskCursorGeometry.lineScale
            ctx.scaleBy(x:scale,y:scale)
            let path=UIBezierPath()
            if remoteCursor == .text {path.move(to:CGPoint(x:0,y:-9));path.addLine(to:CGPoint(x:0,y:9));for yy in [-9.0,9.0] {path.move(to:CGPoint(x:-4,y:yy));path.addLine(to:CGPoint(x:4,y:yy))}}
            else {path.move(to:CGPoint(x:-9,y:0));path.addLine(to:CGPoint(x:9,y:0));path.move(to:CGPoint(x:0,y:-9));path.addLine(to:CGPoint(x:0,y:9))}
            UIColor.black.setStroke();path.lineWidth=3;path.stroke();UIColor.white.setStroke();path.lineWidth=1.3;path.stroke();return
        }
        let size=GDeskCursorGeometry.size
        if let name=remoteCursor.symbol,let image=UIImage(systemName:name,withConfiguration:UIImage.SymbolConfiguration(pointSize:size,weight:.semibold))?.withTintColor(.white,renderingMode:.alwaysOriginal){
            ctx.setShadow(offset:.zero,blur:1.5,color:UIColor.black.cgColor)
            let origin=remoteCursor == .hand ? CGPoint(x:-size/4,y:-size/10):CGPoint(x:-size/2,y:-size/2)
            image.draw(in:CGRect(origin:origin,size:CGSize(width:size,height:size)));return
        }
        let visible=CGRect(x:bounds.minX,y:bounds.minY,width:bounds.width,height:max(0,min(bounds.maxY,e.camera.visibleBottom)-bounds.minY))
        let direction=GDeskCursorGeometry.arrowDirection(at:point,visible:visible)
        ctx.scaleBy(x:direction.width,y:direction.height)
        ctx.move(to:.zero); ctx.addLine(to:CGPoint(x:1,y:18)); ctx.addLine(to:CGPoint(x:5,y:14))
        ctx.addLine(to:CGPoint(x:9,y:21)); ctx.addLine(to:CGPoint(x:12,y:19))
        ctx.addLine(to:CGPoint(x:8,y:12)); ctx.addLine(to:CGPoint(x:15,y:12)); ctx.closePath()
        ctx.setFillColor(UIColor.white.cgColor); ctx.setStrokeColor(UIColor.black.cgColor); ctx.setLineWidth(1.5)
        ctx.drawPath(using:.fillStroke)
    }
    @objc private func hovered(_ g:UIHoverGestureRecognizer) {
        if g.state == .began || g.state == .changed { _ = engine?.hardwareMouse(g.location(in:self)) }
    }
    @objc private func scrolled(_ g:UIPanGestureRecognizer) {
        let p = g.translation(in:self)
        if g.state == .began { lastWheel = .zero }
        if g.state == .began || g.state == .changed || g.state == .ended {
            guard engine?.hardwareMouse(g.location(in:self)) == true else { lastWheel=p;return }
            engine?.wheel(dx:p.x-lastWheel.x,dy:p.y-lastWheel.y); lastWheel=p
        }
    }
    @objc private func trackpadPinched(_ g:UIPinchGestureRecognizer) {
        let p=g.location(in:self)
        if g.state == .began { lastTrackpadAnchor=p }
        if g.state == .began || g.state == .changed || g.state == .ended {
            engine?.hardwarePinch(from:lastTrackpadAnchor,to:p,ratio:g.scale)
            lastTrackpadAnchor=p; g.scale=1
        }
    }
    func gestureRecognizer(_ gestureRecognizer:UIGestureRecognizer,shouldReceive event:UIEvent)->Bool {
        if gestureRecognizer is UIPinchGestureRecognizer { return event.type == .transform }
        if gestureRecognizer is UIPanGestureRecognizer { return event.type == .scroll }
        return true
    }
    func gestureRecognizer(_ gestureRecognizer:UIGestureRecognizer,shouldRecognizeSimultaneouslyWith otherGestureRecognizer:UIGestureRecognizer)->Bool { true }

    private func contacts(_ set:Set<UITouch>,enter:Bool=false) -> [Int:CGPoint] {
        var result = [Int:CGPoint]()
        for touch in set where touch.type != .indirectPointer {
            let oid = ObjectIdentifier(touch)
            if enter && registered[oid] == nil { registered[oid] = nextID; nextID &+= 1 }
            if let id = registered[oid] { result[id] = touch.location(in:self) }
        }
        return result
    }
    private func pointer(_ set:Set<UITouch>,_ event:UIEvent?,phase:UITouch.Phase) {
        guard let t = set.first(where:{$0.type == .indirectPointer}), let engine else { return }
        let point = t.location(in:self)
        let within = engine.hardwareMouse(point,clamp:mouseMask != 0)
        var mask = UInt(truncatingIfNeeded:event?.buttonMask.rawValue ?? 0)
        if phase == .began && mask == 0 { mask = 1 }
        if phase == .ended || phase == .cancelled { mask = 0 }
        for i in 0..<5 {
            let bit = UInt(1)<<i, was = mouseMask&bit != 0, isDown = mask&bit != 0
            if was != isDown && (!isDown || within) { engine.button(i,down:isDown,source:"mouse:\(i)") }
        }
        mouseMask = within ? mask : 0
    }
    override func touchesBegan(_ touches:Set<UITouch>,with event:UIEvent?) {
        if ime.isFirstResponder == false { focusAsNeeded() }
        pointer(touches,event,phase:.began); let c = contacts(touches,enter:true)
        if !c.isEmpty { engine?.touchDown(c,at:event?.timestamp ?? CACurrentMediaTime()) }
    }
    override func touchesMoved(_ touches:Set<UITouch>,with event:UIEvent?) {
        pointer(touches,event,phase:.moved); let c = contacts(touches)
        if !c.isEmpty { engine?.touchMove(c,at:event?.timestamp ?? CACurrentMediaTime()) }
    }
    override func touchesEnded(_ touches:Set<UITouch>,with event:UIEvent?) {
        pointer(touches,event,phase:.ended); let c = contacts(touches)
        if !c.isEmpty { engine?.touchUp(c,at:event?.timestamp ?? CACurrentMediaTime()) }
        for touch in touches { registered.removeValue(forKey:ObjectIdentifier(touch)) }
    }
    override func touchesCancelled(_ touches:Set<UITouch>,with event:UIEvent?) { controller?.releaseAll() }
    private func physical(_ presses:Set<UIPress>,down:Bool)->Set<UIPress> {
        guard !ime.isFirstResponder, let e = engine, e.enabled else { return presses }
        var unhandled = Set<UIPress>()
        func isModifier(_ p:UIPress)->Bool { p.key.map { (224...231).contains($0.keyCode.rawValue) } ?? false }
        let ordered = presses.sorted { a,b in isModifier(a) != isModifier(b) && (down ? isModifier(a):isModifier(b)) }
        for press in ordered {
            guard let key = press.key else { unhandled.insert(press); continue }
            var flags = Set<Int>()
            for (flag,vk):(UIKeyModifierFlags,Int) in [(.shift,16),(.control,17),(.alternate,18),(.command,91)] {
                if key.modifierFlags.contains(flag) { flags.insert(vk) }
            }
            if !e.physical(hid:key.keyCode.rawValue,down:down,flags:flags,at:CACurrentMediaTime()) { unhandled.insert(press) }
        }
        return unhandled
    }
    override func pressesBegan(_ presses:Set<UIPress>,with event:UIPressesEvent?) {
        let other = physical(presses,down:true); if !other.isEmpty { super.pressesBegan(other,with:event) }
    }
    override func pressesEnded(_ presses:Set<UIPress>,with event:UIPressesEvent?) {
        let other = physical(presses,down:false); if !other.isEmpty { super.pressesEnded(other,with:event) }
    }
    override func pressesCancelled(_ presses:Set<UIPress>,with event:UIPressesEvent?) {
        controller?.releaseAll(); super.pressesCancelled(presses,with:event)
    }
    override func resignFirstResponder()->Bool {
        let result = super.resignFirstResponder()
        if result { controller?.releaseAll() }
        return result
    }
}

private final class GDeskTickForwarder:NSObject {
    @MainActor weak var view:GDeskInputView?
    @MainActor init(_ view:GDeskInputView) { self.view=view; super.init() }
    @MainActor @objc func step(_ display:CADisplayLink) {
        if let view { view.tick(display) } else { display.invalidate() }
    }
}
#endif
