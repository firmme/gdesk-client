import SwiftUI
import UIKit

enum DeskToolbarEdge:Equatable { case leading,trailing }

/// Handles only local chrome. The remote session, video canvas and pointer
/// mapping must not depend on toolbar size or position.
@MainActor final class DeskFloatingToolbarState:ObservableObject {
    static let timeout:Duration = .seconds(5)
    static let handleSize=CGSize(width:36,height:48)
    @Published private(set) var expanded=true
    @Published private(set) var edge:DeskToolbarEdge = .leading
    @Published private(set) var heightFraction:CGFloat=0
    @Published private(set) var dragOffset=CGSize.zero
    private var task:Task<Void,Never>?
    private var mounted=false, suspended=false
    private var ticket=UUID()

    func mount(suspended:Bool){mounted=true;self.suspended=suspended;interact()}
    func unmount(){mounted=false;cancelTimer();cancelDrag()}
    func setSuspended(_ value:Bool){
        guard value != suspended else{return}
        suspended=value;interact()
    }
    func interact(){
        cancelTimer()
        guard mounted,expanded,!suspended else{return}
        let revision=ticket
        task=Task{[weak self] in
            do{try await Task.sleep(for:Self.timeout)}catch{return}
            guard let self,!Task.isCancelled,self.ticket==revision,self.mounted,!self.suspended else{return}
            self.fold()
        }
    }
    private func cancelTimer(){ticket=UUID();task?.cancel();task=nil}
    func unfold(){cancelDrag();expanded=true;interact()}
    func fold(){cancelTimer();expanded=false;cancelDrag()}
    func cancelDrag(){if dragOffset != .zero{dragOffset = .zero}}

    static func centerY(fraction:CGFloat,height:CGFloat,controlHeight:CGFloat)->CGFloat{
        let half=controlHeight/2
        guard height>controlHeight else{return max(0,height/2)}
        return half+min(1,max(0,fraction))*(height-controlHeight)
    }
    func handleFrame(in area:CGSize)->CGRect{
        let width=min(Self.handleSize.width,max(0,area.width)),height=min(Self.handleSize.height,max(0,area.height))
        let baseX=edge == .leading ? 0:max(0,area.width-width)
        let baseY=Self.centerY(fraction:heightFraction,height:area.height,controlHeight:height)-height/2
        return CGRect(x:min(max(0,area.width-width),max(0,baseX+dragOffset.width)),
                      y:min(max(0,area.height-height),max(0,baseY+dragOffset.height)),width:width,height:height)
    }
    func drag(_ offset:CGSize,finished:Bool,in area:CGSize){
        guard !expanded,area.width>0,area.height>0,offset.width.isFinite,offset.height.isFinite else{return}
        dragOffset=offset
        guard finished else{return}
        let final=handleFrame(in:area)
        edge=final.midX<area.width/2 ? .leading:.trailing
        let travel=max(0,area.height-final.height)
        heightFraction=travel>0 ? min(1,max(0,final.minY/travel)):0
        dragOffset = .zero
    }
}

/// Native target-action controls are used for keyboard/AT interoperability and
/// to ensure a completed pan can never also trigger the handle's tap action.
@MainActor final class DeskToolbarNativeButton:UIButton {
    enum Role:Equatable {case handle(DeskToolbarEdge),fold,disconnect}
    private var toolbarRole:Role
    private var action:(()->Void)?
    private var dragAction:((CGSize,Bool)->Void)?
    private var cancelAction:(()->Void)?
    private(set) var dragging=false
    private lazy var panRecognizer:UIPanGestureRecognizer={
        let recognizer=UIPanGestureRecognizer(target:self,action:#selector(panned(_:)))
        recognizer.minimumNumberOfTouches=1;recognizer.maximumNumberOfTouches=1
        recognizer.cancelsTouchesInView=true
        return recognizer
    }()
    init(role:Role){
        self.toolbarRole=role;super.init(frame:.zero)
        clipsToBounds=true
        isAccessibilityElement=true
        addTarget(self,action:#selector(activate),for:.touchUpInside)
        addGestureRecognizer(panRecognizer)
        configure(role:role,action:{},drag:nil,cancel:nil)
    }
    required init?(coder:NSCoder){fatalError()}
    func configure(role:Role,action:@escaping()->Void,drag:((CGSize,Bool)->Void)?,cancel:(()->Void)?){
        self.toolbarRole=role;self.action=action;dragAction=drag;cancelAction=cancel
        let icon:String,label:String,identifier:String,color:UIColor
        switch role{
        case .handle(let edge):
            icon=edge == .leading ? "chevron.right":"chevron.left";label="展开工具栏";identifier="session.toolbar.expand";color = .label
            panRecognizer.isEnabled=true
        case .fold:
            icon="chevron.left.2";label="收起工具栏";identifier="session.toolbar.collapse";color = .label
            panRecognizer.isEnabled=false
        case .disconnect:
            icon="rectangle.portrait.and.arrow.right";label="断开远程连接";identifier="session.disconnect";color = .systemRed
            panRecognizer.isEnabled=false
        }
        var cfg=UIButton.Configuration.plain()
        cfg.baseForegroundColor=color;cfg.contentInsets = .zero
        cfg.image=UIImage(systemName:icon,withConfiguration:UIImage.SymbolConfiguration(pointSize:17,weight:.semibold))
        configuration=cfg;accessibilityLabel=label;accessibilityIdentifier=identifier
        accessibilityHint=drag == nil ? nil:"拖动可调整屏幕边缘位置"
    }
    @objc private func activate(){guard !dragging,panRecognizer.state != .ended else{return};action?()}
    override func accessibilityActivate()->Bool{guard !dragging else{return false};action?();return true}
    @objc private func panned(_ recognizer:UIPanGestureRecognizer){
        let offset=recognizer.translation(in:window)
        applyPan(CGSize(width:offset.x,height:offset.y),phase:recognizer.state)
    }
    // This is the same drag path used by UIKit's actual pan recognizer. The
    // app-hosted test drives its phases without private synthetic touch APIs.
    func applyPan(_ offset:CGSize,phase:UIGestureRecognizer.State){
        guard case .handle=toolbarRole else{return}
        switch phase{
        case .began,.changed:dragging=true;dragAction?(offset,false)
        case .ended:
            dragAction?(offset,true)
            DispatchQueue.main.async{[weak self] in self?.dragging=false}
        case .cancelled,.failed:
            cancelAction?();dragging=false
        default:break
        }
    }
    func retire(){action=nil;dragAction=nil;cancelAction=nil}
}

/// A native hit target for menu/keyboard actions inside the glass toolbar.
/// UIKit buttons retain the entire 44pt interactive area on physical iPad.
struct DeskToolbarCommand:UIViewRepresentable{
    let icon:String
    let label:String
    var identifier:String?=nil
    var enabled:Bool=true
    var title:String?=nil
    var longAction:(()->Void)?=nil
    var interaction:(()->Void)?=nil
    let action:()->Void
    func makeUIView(context:Context)->DeskToolbarCommandButton{DeskToolbarCommandButton()}
    func sizeThatFits(_ proposal:ProposedViewSize,uiView:DeskToolbarCommandButton,context:Context)->CGSize?{
        CGSize(width:max(0,proposal.width ?? 44),height:max(0,proposal.height ?? 44))
    }
    func updateUIView(_ view:DeskToolbarCommandButton,context:Context){
        view.configure(icon:icon,label:label,identifier:identifier,enabled:enabled,title:title,longAction:longAction,interaction:interaction,action:action)
    }
    static func dismantleUIView(_ view:DeskToolbarCommandButton,coordinator:()){view.retire()}
}
@MainActor final class DeskToolbarCommandButton:UIButton{
    private var action:(()->Void)?
    private var longAction:(()->Void)?
    private var interaction:(()->Void)?
    private lazy var hold=UILongPressGestureRecognizer(target:self,action:#selector(held(_:)))
    init(){
        super.init(frame:.zero)
        clipsToBounds=true
        isAccessibilityElement=true
        addTarget(self,action:#selector(activate),for:.touchUpInside)
        addTarget(self,action:#selector(touchStarted),for:.touchDown)
        hold.minimumPressDuration=0.45;hold.cancelsTouchesInView=true
        addGestureRecognizer(hold)
    }
    required init?(coder:NSCoder){fatalError()}
    func configure(icon:String,label:String,identifier:String?,enabled:Bool,title:String?,longAction:(()->Void)?,interaction:(()->Void)?=nil,action:@escaping()->Void){
        self.action=action;self.longAction=longAction;self.interaction=interaction
        var cfg=UIButton.Configuration.plain()
        cfg.baseForegroundColor = .label
        cfg.contentInsets = title == nil ? .zero : NSDirectionalEdgeInsets(top:0,leading:5,bottom:0,trailing:5)
        cfg.image=UIImage(systemName:icon,withConfiguration:UIImage.SymbolConfiguration(pointSize:17,weight:.semibold))
        cfg.imagePlacement = .leading;cfg.imagePadding=5
        cfg.title=title;cfg.titleLineBreakMode = .byTruncatingTail
        cfg.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer{ attrs in
            var value=attrs;value.font = UIFont.systemFont(ofSize:13,weight:.medium);return value
        }
        configuration=cfg;titleLabel?.numberOfLines=1;titleLabel?.lineBreakMode = .byTruncatingTail;titleLabel?.clipsToBounds=true
        imageView?.setContentCompressionResistancePriority(.required,for:.horizontal)
        titleLabel?.setContentCompressionResistancePriority(.defaultLow,for:.horizontal)
        isEnabled=enabled;accessibilityLabel=label;accessibilityIdentifier=identifier
        hold.isEnabled=longAction != nil
        accessibilityCustomActions=longAction == nil ? [] : [UIAccessibilityCustomAction(name:"选择键盘"){[weak self] _ in self?.longAction?();return true}]
    }
    @objc private func touchStarted(){if isEnabled{interaction?()}}
    @objc private func activate(){guard isEnabled,hold.state != .began,hold.state != .changed else{return};action?()}
    override func accessibilityActivate()->Bool{guard isEnabled else{return false};action?();return true}
    @objc private func held(_ g:UILongPressGestureRecognizer){if g.state == .began && isEnabled{longAction?()}}
    func retire(){action=nil;longAction=nil;interaction=nil;accessibilityCustomActions=[]}
}

struct DeskToolbarButton:UIViewRepresentable{
    let role:DeskToolbarNativeButton.Role
    let action:()->Void
    var drag:((CGSize,Bool)->Void)?=nil
    var cancel:(()->Void)?=nil
    func makeUIView(context:Context)->DeskToolbarNativeButton{DeskToolbarNativeButton(role:role)}
    func sizeThatFits(_ proposal:ProposedViewSize,uiView:DeskToolbarNativeButton,context:Context)->CGSize?{
        CGSize(width:max(0,proposal.width ?? 44),height:max(0,proposal.height ?? 44))
    }
    func updateUIView(_ button:DeskToolbarNativeButton,context:Context){
        button.configure(role:role,action:action,drag:drag,cancel:cancel)
    }
    static func dismantleUIView(_ button:DeskToolbarNativeButton,coordinator:()){button.retire()}
}

/// Only the actual controls are interactive. A transparent background never
/// takes touches from the remote desktop or adds an invisible hit strip.
struct DeskFloatingToolbar<Content:View>:View{
    @ObservedObject var model:DeskFloatingToolbarState
    let suspended:Bool
    let visibleHeight:CGFloat?
    @ViewBuilder var content:(CGFloat)->Content
    var body:some View{
        GeometryReader{geo in
            let area=CGSize(width:geo.size.width,height:min(geo.size.height,visibleHeight ?? geo.size.height))
            ZStack(alignment:.topLeading){
                Color.clear.allowsHitTesting(false)
                if model.expanded && area.height>=44{
                    let y=DeskFloatingToolbarState.centerY(fraction:model.heightFraction,height:area.height,controlHeight:44)
                    content(area.width)
                        .fixedSize(horizontal:true,vertical:true)
                        .padding(.horizontal,4)
                        .frame(width:geo.size.width,alignment:model.edge == .leading ? .leading:.trailing)
                        .offset(y:max(0,y-22))
                }else if !model.expanded && area.height>=20{
                    let frame=model.handleFrame(in:area)
                    let radius=frame.height/2
                    let leading=model.edge == .leading
                    let shape=UnevenRoundedRectangle(topLeadingRadius:leading ? 0:radius,
                        bottomLeadingRadius:leading ? 0:radius,bottomTrailingRadius:leading ? radius:0,
                        topTrailingRadius:leading ? radius:0)
                    DeskToolbarButton(role:.handle(model.edge),action:model.unfold,
                        drag:{model.drag($0,finished:$1,in:area)},cancel:model.cancelDrag)
                        .frame(width:frame.width,height:frame.height)
                        .background(.regularMaterial,in:shape)
                        .clipShape(shape)
                        .position(x:frame.midX,y:frame.midY)
                }
            }
            .onChange(of:area){_,_ in model.cancelDrag()}
        }
        .onAppear{model.mount(suspended:suspended)}
        .onChange(of:suspended){_,value in model.setSuspended(value)}
        .onDisappear{model.unmount()}
        // Switching between chrome and handle is atomic: no obsolete button
        // remains hit-testable during an overlapping transition.
        .animation(.easeOut(duration:0.16),value:model.edge)
    }
}
