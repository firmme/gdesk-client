import SwiftUI
import UIKit

/// Prefer UIKit scene rotation. If iPadOS or orientation lock rejects it,
/// rotate the entire interactive GDesk content locally with a swapped canvas.
/// The remote viewport, capture and input consume the same logical size.
enum DeskInterfaceDirection:Equatable {
    case portrait,landscape
    init?(_ orientation:UIInterfaceOrientation){
        if orientation.isPortrait {self = .portrait}
        else if orientation.isLandscape {self = .landscape}
        else{return nil}
    }
    var opposite:Self{self == .portrait ? .landscape:.portrait}
    var title:String{self == .portrait ? "竖屏":"横屏"}
    var mask:UIInterfaceOrientationMask{self == .portrait ? .portrait:.landscape}
}

/// Video and input use the full physical scene. Safe-area insets belong
/// only to interactive local chrome; they must never shrink the remote mode.
struct DeskSceneCanvas:Equatable {
    let size:CGSize
    let scale:CGFloat
    let chromeInsets:UIEdgeInsets
    init?(bounds:CGRect,insets:UIEdgeInsets,scale:CGFloat){
        guard bounds.width.isFinite,bounds.height.isFinite,bounds.width>0,bounds.height>0,
              scale.isFinite,scale>0 else{return nil}
        size=bounds.size;self.scale=scale;chromeInsets=insets
    }
    func rotated(clockwise:Bool)->Self?{
        let i=chromeInsets
        let logicalInsets=clockwise
            ? UIEdgeInsets(top:i.right,left:i.top,bottom:i.left,right:i.bottom)
            : UIEdgeInsets(top:i.left,left:i.bottom,bottom:i.right,right:i.top)
        return Self(bounds:CGRect(origin:.zero,size:CGSize(width:size.height,height:size.width)),
                    insets:logicalInsets,scale:scale)
    }
    /// Keep known hardware insets during transient scene/keyboard geometry
    /// changes. A 90-degree mismatch conservatively reserves both sides.
    func safeChromeInsets(for stage:CGSize)->UIEdgeInsets{
        let i=chromeInsets
        if (stage.width>stage.height)==(size.width>size.height){return i}
        let horizontal=max(i.top,i.bottom),vertical=max(i.left,i.right)
        return UIEdgeInsets(top:vertical,left:horizontal,bottom:vertical,right:horizontal)
    }
    /// Reserve only the measured hardware/system safe edges. Keyboard
    /// coverage is handled separately by the local camera.
    static func contentInsets(_ safe:UIEdgeInsets,stage:CGSize,protected:Bool)->UIEdgeInsets{
        guard protected,stage.width>0,stage.height>0 else{return .zero}
        let top=min(max(0,safe.top),stage.height/4)
        let bottom=min(max(0,safe.bottom),stage.height/4)
        let left=min(max(0,safe.left),stage.width/4)
        let right=min(max(0,safe.right),stage.width/4)
        return UIEdgeInsets(top:top,left:left,bottom:bottom,right:right)
    }
    func matches(_ stage:CGSize)->Bool{
        abs(stage.width-size.width)<1 && abs(stage.height-size.height)<1
    }
}
@MainActor final class DeskSessionOrientation:ObservableObject {
    @Published private(set) var direction:DeskInterfaceDirection?
    @Published private(set) var canvas:DeskSceneCanvas?
    @Published private(set) var isRotating=false
    @Published private(set) var localRotation=false
    @Published private(set) var failure:String?
    private var physicalDirection:DeskInterfaceDirection?
    private let retainsSessionDirection:Bool
    @Published private var pendingEntry:DeskInterfaceDirection?
    private var savedDirection:DeskInterfaceDirection?
    private var sessionActive=false
    init(retainsSessionDirection:Bool=false){self.retainsSessionDirection=retainsSessionDirection}
    var readyForViewport:Bool{canvas != nil && pendingEntry == nil && !isRotating}
    func beginSession(preferred:DeskInterfaceDirection?){
        guard retainsSessionDirection else{return}
        sessionActive=true;savedDirection=nil
        pendingEntry=manualRotationAvailable ? preferred:nil
        if window != nil{refresh()}
    }
    func endSession(){
        sessionActive=false;pendingEntry=nil;savedDirection=nil;stopRequest()
    }
    var rotationDegrees:Double{localRotation ? (direction == .landscape ? 90 : -90) : 0}
    private weak var window:UIWindow?
    private var anchor:UUID?
    private var requestID:UUID?
    private var target:DeskInterfaceDirection?
    private var watch:Task<Void,Never>?
    private var homeReturnTask:Task<Void,Never>?
    var activeScene:Bool{
        window?.windowScene?.activationState == .foregroundActive && UIApplication.shared.applicationState == .active
    }
    var manualRotationAvailable:Bool{UIDevice.current.userInterfaceIdiom != .pad}
    var canRotate:Bool{manualRotationAvailable && activeScene && direction != nil && !isRotating}
    var actionTitle:String{direction.map{"切换为"+$0.opposite.title} ?? "旋转屏幕"}

    /// Only use the actual window containing the screen. Do not pick an arbitrary
    /// connected scene, use device accelerometer values, or force orientation via KVC.
    func attach(_ window:UIWindow?,anchor id:UUID){
        if let window{
            if self.window !== window || anchor != id{
                if sessionActive && retainsSessionDirection && manualRotationAvailable && pendingEntry==nil {
                    pendingEntry=direction ?? savedDirection
                }
                stopRequest();self.window=window;anchor=id
                if direction != nil {direction=nil};canvas=nil;physicalDirection=nil;localRotation=false
            }
            refresh()
        }else{detach(anchor:id)}
    }
    func detach(anchor id:UUID){
        guard anchor==id else{return}
        if sessionActive && retainsSessionDirection && manualRotationAvailable{savedDirection=direction ?? pendingEntry ?? savedDirection}
        stopRequest();window=nil;anchor=nil
        direction=nil;failure=nil;canvas=nil;physicalDirection=nil;localRotation=false
    }
    func refresh(){
        guard let window,let scene=window.windowScene else{return}
        let actual=DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)
        if let actual,let previous=physicalDirection,actual != previous,localRotation{localRotation=false}
        physicalDirection=actual
        let scale=window.traitCollection.displayScale>0 ? window.traitCollection.displayScale:scene.screen.scale
        if let physical=DeskSceneCanvas(bounds:window.bounds,insets:window.safeAreaInsets,scale:scale){
            let logical=localRotation ? physical.rotated(clockwise:actual == .portrait) : physical
            if logical != canvas{canvas=logical}
        }
        let effective=localRotation ? actual?.opposite:actual
        if effective != direction{direction=effective}
        if target != nil,actual==target{stopRequest()}
        // When a full-screen presenter is recreated, recover the existing
        // logical direction once. Ordinary system rotations remain available.
        if manualRotationAvailable,let wanted=pendingEntry,let actual,activeScene {
            pendingEntry=nil
            if effective != wanted,actual != wanted { _=request(wanted) }
            else if effective != wanted {localRotation=false;refresh()}
        }
    }
    func clearFailure(){failure=nil}

    /// The fullscreen cover can be dismissed while the scene is still in the
    /// remote session's landscape orientation. Restore the phone's home page
    /// through its own UIWindow after dismissal, not via a rotated SwiftUI view.
    /// A reconnect retains the cover and never calls this path.
    func restoreHomePortrait(while shouldRestore:@escaping @MainActor ()->Bool,onRestored:@escaping @MainActor ()->Void){
        guard manualRotationAvailable else{return}
        homeReturnTask?.cancel()
        homeReturnTask=Task{[weak self] in
            for _ in 0..<8{
                guard !Task.isCancelled,shouldRestore(),let self else{return}
                if let window=self.window,let scene=window.windowScene,self.activeScene{
                    if scene.effectiveGeometry.interfaceOrientation.isPortrait{
                        DeskQATrace.event("home portrait restored")
                        onRestored();return
                    }
                    if let root=window.rootViewController{
                        root.setNeedsUpdateOfSupportedInterfaceOrientations()
                        var visible=root
                        while let next=visible.presentedViewController,!next.isBeingDismissed{visible=next}
                        visible.setNeedsUpdateOfSupportedInterfaceOrientations()
                    }
                    scene.requestGeometryUpdate(.iOS(interfaceOrientations:.portrait)){error in
                        Task{@MainActor in DeskQATrace.event("home portrait request rejected code=\((error as NSError).code)")}
                    }
                }
                try? await Task.sleep(for:.milliseconds(200))
            }
        }
    }

    @discardableResult func toggle()->Bool {
        guard manualRotationAvailable else{return false}
        refresh()
        if localRotation{localRotation=false;refresh();return true}
        guard let actual=direction else{return false}
        return request(actual.opposite)
    }
    /// Requests the supported scene geometry through the iOS 16+ public API.
    /// Normal automatic device rotation remains available; no global or persistent
    /// mask/rotation lock is installed, including on iPad multitasking windows.
    @discardableResult func request(_ wanted:DeskInterfaceDirection)->Bool {
        guard manualRotationAvailable else{return false}
        refresh()
        guard !isRotating,let window,let scene=window.windowScene,
              scene.activationState == .foregroundActive,let current=direction else{return false}
        if current==wanted{return true}
        failure=nil
        // Re-evaluate the real presented controller's orientation support. The
        // application declares portrait + landscape in Info.plist on both devices.
        if let root=window.rootViewController{
            root.setNeedsUpdateOfSupportedInterfaceOrientations()
            var presented=root
            while let next=presented.presentedViewController, !next.isBeingDismissed{presented=next}
            presented.setNeedsUpdateOfSupportedInterfaceOrientations()
            guard !presented.supportedInterfaceOrientations.intersection(wanted.mask).isEmpty else{
                localRotation=true;refresh();return true
            }
        }
        let id=UUID()
        requestID=id;target=wanted;isRotating=true
        scene.requestGeometryUpdate(.iOS(interfaceOrientations:wanted.mask)){[weak self] _ in
            Task { @MainActor in self?.reject(id) }
        }
        // UIKit calls the error handler on denial, but has no success callback.
        // Real scene geometry (not a requested value) confirms completion.
        watch=Task{[weak self] in
            for _ in 0..<75{
                try? await Task.sleep(nanoseconds:40_000_000)
                guard !Task.isCancelled,let self,self.requestID==id else{return}
                self.refresh()
            }
            self?.reject(id)
        }
        return true
    }
    private func reject(_ id:UUID){
        guard requestID==id else{return}
        refresh()
        guard requestID==id else{return}
        let wanted=target
        stopRequest()
        // The device orientation lock belongs to the OS. Keep it intact,
        // but rotate our own view and input coordinate space as a fallback.
        if let physical=physicalDirection,let wanted,physical != wanted {
            localRotation=true;refresh()
        }else{failure="当前窗口无法旋转，请稍后重试。"}
    }
    private func stopRequest(){
        watch?.cancel();watch=nil;requestID=nil;target=nil
        if isRotating{isRotating=false}
    }
}

/// Captures the UIView's real UIWindow without creating a second window or reading an
/// unrelated app scene. Layout/keyboard changes only sample orientation, never request it.
struct DeskOrientationAnchor:UIViewRepresentable {
    let orientation:DeskSessionOrientation
    func makeUIView(context:Context)->DeskOrientationProbe {
        DeskOrientationProbe(orientation:orientation)
    }
    func updateUIView(_ view:DeskOrientationProbe,context:Context){view.sample()}
    static func dismantleUIView(_ view:DeskOrientationProbe,coordinator:()){view.retire()}
}
@MainActor final class DeskOrientationProbe:UIView {
    private weak var orientation:DeskSessionOrientation?
    private let id=UUID()
    private var retired=false,queued=false
    init(orientation:DeskSessionOrientation){
        self.orientation=orientation
        super.init(frame:.zero)
        isUserInteractionEnabled=false;isOpaque=false;isAccessibilityElement=false
    }
    required init?(coder:NSCoder){fatalError()}
    override func didMoveToWindow(){super.didMoveToWindow();sample()}
    override func layoutSubviews(){super.layoutSubviews();sample()}
    func sample(){
        guard !retired,!queued else{return}
        queued=true
        // Never publish ObservableObject changes synchronously from SwiftUI's
        // UIViewRepresentable update/layout pass.
        DispatchQueue.main.async {[weak self] in
            guard let self else{return}
            self.queued=false
            guard !self.retired else{return}
            self.orientation?.attach(self.window,anchor:self.id)
        }
    }
    func retire(){
        retired=true
        let owner=orientation,token=id
        orientation=nil
        DispatchQueue.main.async{owner?.detach(anchor:token)}
    }
}

/// Native target/action control keeps the same compact toolbar styling and permits
/// iOS accessibility and app-hosted UI tests to activate the exact shipping action.
struct DeskRotateButton:View {
    @ObservedObject var orientation:DeskSessionOrientation
    let beforeRotation:()->Void
    var body:some View{
        DeskRotateRepresentation(orientation:orientation,beforeRotation:beforeRotation)
    }
}
private struct DeskRotateRepresentation:UIViewRepresentable{
    let orientation:DeskSessionOrientation
    let beforeRotation:()->Void
    func sizeThatFits(_ proposal:ProposedViewSize,uiView:DeskRotateNativeButton,context:Context)->CGSize?{
        CGSize(width:max(0,proposal.width ?? 44),height:max(0,proposal.height ?? 44))
    }
    func makeUIView(context:Context)->DeskRotateNativeButton{
        DeskRotateNativeButton()
    }
    func updateUIView(_ button:DeskRotateNativeButton,context:Context){
        button.configure(orientation:orientation,beforeRotation:beforeRotation)
    }
    static func dismantleUIView(_ button:DeskRotateNativeButton,coordinator:()){
        button.clear()
    }
}
@MainActor final class DeskRotateNativeButton:UIButton{
    private weak var orientation:DeskSessionOrientation?
    private var beforeRotation:(()->Void)?
    init(){
        super.init(frame:.zero)
        clipsToBounds=true
        var cfg=UIButton.Configuration.plain()
        cfg.baseForegroundColor = .label
        cfg.contentInsets = NSDirectionalEdgeInsets(top:0,leading:0,bottom:0,trailing:0)
        cfg.image=UIImage(systemName:"rotate.right",withConfiguration:UIImage.SymbolConfiguration(pointSize:17,weight:.regular))
        configuration=cfg
        accessibilityIdentifier="session.rotate"
        isAccessibilityElement=true
        addTarget(self,action:#selector(rotate),for:.touchUpInside)
    }
    required init?(coder:NSCoder){fatalError()}
    func configure(orientation:DeskSessionOrientation,beforeRotation:@escaping()->Void){
        self.orientation=orientation;self.beforeRotation=beforeRotation
        isEnabled=orientation.canRotate
        accessibilityLabel=orientation.actionTitle
        if configuration?.showsActivityIndicator != orientation.isRotating{
            configuration?.showsActivityIndicator=orientation.isRotating
        }
    }
    @objc private func rotate(){
        guard let orientation,orientation.canRotate else{return}
        beforeRotation?()
        _ = orientation.toggle()
    }
    func clear(){orientation=nil;beforeRotation=nil;isEnabled=false}
}
