import SwiftUI
import UIKit

/// Orientation is always the real UIKit scene orientation. Never substitute a
/// transformed view for system rotation: safe areas, home indicator, input,
/// and remote viewport must agree.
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
    @Published private(set) var failure:String?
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
                if direction != nil {direction=nil};canvas=nil
            }
            refresh()
        }else{detach(anchor:id)}
    }
    func detach(anchor id:UUID){
        guard anchor==id else{return}
        if sessionActive && retainsSessionDirection && manualRotationAvailable{savedDirection=direction ?? pendingEntry ?? savedDirection}
        stopRequest();window=nil;anchor=nil
        direction=nil;failure=nil;canvas=nil
    }
    func refresh(){
        guard let window,let scene=window.windowScene else{return}
        let actual=DeskInterfaceDirection(scene.effectiveGeometry.interfaceOrientation)
        let scale=window.traitCollection.displayScale>0 ? window.traitCollection.displayScale:scene.screen.scale
        if let physical=DeskSceneCanvas(bounds:window.bounds,insets:window.safeAreaInsets,scale:scale),physical != canvas{
            canvas=physical
        }
        if actual != direction{direction=actual}
        // The system may report orientation before the window has resized.
        // On phones wait until BOTH scene direction and actual window geometry
        // agree, so the host never receives a synthetic transposed viewport.
        if let target,actual==target,let canvas,
           (canvas.size.width>canvas.size.height)==(target == .landscape){stopRequest()}
        if manualRotationAvailable,let wanted=pendingEntry,let actual,activeScene {
            pendingEntry=nil
            if actual != wanted{_=request(wanted)}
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
        let id=UUID()
        requestID=id;target=wanted;isRotating=true
        // The More sheet/keyboard may be finishing a transition. Request
        // geometry once the actual full-screen controller is stable, retry
        // transient rejections briefly, and never manufacture a direction.
        watch=Task{[weak self,weak window,weak scene] in
            var lastAttempt=Date.distantPast
            var attempts=0
            for _ in 0..<75{
                guard !Task.isCancelled,let self,self.requestID==id,
                      let window,let scene,window.windowScene===scene else{return}
                self.refresh()
                guard self.requestID==id else{return}
                if self.activeScene,Date().timeIntervalSince(lastAttempt)>=0.45,
                   attempts<4,let root=window.rootViewController{
                    var controllers=[root]
                    var visible=root
                    while let next=visible.presentedViewController{
                        controllers.append(next);visible=next
                    }
                    let transitioning=controllers.contains{$0.isBeingPresented || $0.isBeingDismissed || $0.transitionCoordinator?.isAnimated == true}
                    if !transitioning{
                        for controller in controllers{controller.setNeedsUpdateOfSupportedInterfaceOrientations()}
                        if !visible.supportedInterfaceOrientations.intersection(wanted.mask).isEmpty{
                            lastAttempt=Date();attempts+=1
                            scene.requestGeometryUpdate(.iOS(interfaceOrientations:wanted.mask)){error in
                                Task{@MainActor in
                                    DeskQATrace.event("system rotation request rejected code=\((error as NSError).code)")
                                }
                            }
                        }
                    }
                }
                try? await Task.sleep(for:.milliseconds(40))
            }
            self?.reject(id)
        }
        return true
    }
    private func reject(_ id:UUID){
        guard requestID==id else{return}
        refresh()
        guard requestID==id else{return}
        stopRequest()
        // System denial is a genuine failure, not a successful local rotation.
        failure="系统未允许旋转，请检查方向锁定后重试。"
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
    var menuAction:(()->Void)?=nil
    var body:some View{
        DeskRotateRepresentation(orientation:orientation,beforeRotation:beforeRotation,menuAction:menuAction)
    }
}
private struct DeskRotateRepresentation:UIViewRepresentable{
    let orientation:DeskSessionOrientation
    let beforeRotation:()->Void
    let menuAction:(()->Void)?
    func sizeThatFits(_ proposal:ProposedViewSize,uiView:DeskRotateNativeButton,context:Context)->CGSize?{
        CGSize(width:max(0,proposal.width ?? 44),height:max(0,proposal.height ?? 44))
    }
    func makeUIView(context:Context)->DeskRotateNativeButton{
        DeskRotateNativeButton()
    }
    func updateUIView(_ button:DeskRotateNativeButton,context:Context){
        button.configure(orientation:orientation,beforeRotation:beforeRotation,menuAction:menuAction)
    }
    static func dismantleUIView(_ button:DeskRotateNativeButton,coordinator:()){
        button.clear()
    }
}
@MainActor final class DeskRotateNativeButton:UIButton{
    private weak var orientation:DeskSessionOrientation?
    private var beforeRotation:(()->Void)?
    private var menuAction:(()->Void)?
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
    func configure(orientation:DeskSessionOrientation,beforeRotation:@escaping()->Void,menuAction:(()->Void)?=nil){
        self.orientation=orientation;self.beforeRotation=beforeRotation;self.menuAction=menuAction
        if var cfg=configuration {
            cfg.image=UIImage(systemName:"rotate.right",withConfiguration:UIImage.SymbolConfiguration(pointSize:menuAction == nil ? 17:21,weight:.medium))
            cfg.title=menuAction == nil ? nil:"旋转"
            cfg.imagePlacement = .top
            cfg.imagePadding=5
            cfg.titleTextAttributesTransformer=UIConfigurationTextAttributesTransformer{incoming in
                var result=incoming;result.font=UIFont.systemFont(ofSize:12,weight:.semibold);return result
            }
            configuration=cfg
        }
        isEnabled=orientation.canRotate
        accessibilityLabel=orientation.actionTitle
        if configuration?.showsActivityIndicator != orientation.isRotating{
            configuration?.showsActivityIndicator=orientation.isRotating
        }
    }
    @objc private func rotate(){
        guard let orientation,orientation.canRotate else{return}
        beforeRotation?()
        if let menuAction{menuAction()}else{_=orientation.toggle()}
    }
    func clear(){orientation=nil;beforeRotation=nil;menuAction=nil;isEnabled=false}
}
