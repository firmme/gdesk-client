#if canImport(UIKit)
import SwiftUI
import UIKit
import QuartzCore

struct GDeskKeyboardButton: View {
    @ObservedObject var controller:GDeskInteractionController
    var onInteraction:()->Void = {}
    var onKeyboardPreference:(GDeskInteractionController.KeyboardKind)->Void = {_ in}
    var onFloatingPreference:(Bool)->Void = {_ in}
    private func choose(_ kind:GDeskInteractionController.KeyboardKind){
        controller.choose(kind);onKeyboardPreference(kind)
    }
    var width:CGFloat=44
    var body:some View {
        DeskToolbarCommand(icon:controller.showing ? "keyboard.fill":"keyboard",label:"键盘",
                           identifier:"session.keyboard",enabled:controller.engine.enabled,
                           longAction:{onInteraction();controller.openMenu()},interaction:onInteraction,
                           action:{onInteraction();controller.toolbarTap()})
        .frame(width:width,height:44).clipped().contentShape(Rectangle())
        .accessibilityHint("轻点展开或收起键盘，连续点两次选择输入方式。")
        .confirmationDialog("选择键盘",isPresented:$controller.choosing,titleVisibility:.visible) {
            if controller.engine.allowText { Button("系统输入法") { choose(.system) } }
            Button("电脑键盘") { choose(.computer) }
            Button("外接键盘直通") { choose(.external) }
            Button(controller.floating ? "电脑键盘贴底显示":"电脑键盘悬浮显示") {
                controller.floating.toggle();onFloatingPreference(controller.floating);choose(.computer)
            }
            Button("收起键盘",role:.cancel) { controller.closeKeyboard() }
        } message:{
            Text(controller.engine.allowText ? "系统输入法会直接上屏。外接键盘可按原键位发送。" : "此会话未提供直接文本输入，可使用电脑键盘或外接键盘。")
        }
    }
}

private struct GDeskDockedKeyboardHeight:PreferenceKey{
    static let defaultValue:CGFloat=0
    static func reduce(value:inout CGFloat,nextValue:()->CGFloat){value=max(value,nextValue())}
}
struct GDeskInteractionAccessories: View {
    @ObservedObject var controller:GDeskInteractionController
    var safeInsets:UIEdgeInsets = .zero
    @State private var offset = CGSize.zero
    @GestureState private var drag = CGSize.zero
    var body:some View {
        GeometryReader { g in
            if !controller.inputHint.isEmpty {
                Text(controller.inputHint).font(.footnote).padding(8)
                    .background(.regularMaterial,in:RoundedRectangle(cornerRadius:10))
                    .frame(maxWidth:.infinity,alignment:.center).padding(.top,58)
                    .allowsHitTesting(false)
            }
            if controller.showing && controller.kind == .computer {
                let width = controller.floating ? min(max(0,g.size.width-12),480) : g.size.width
                let row = max(23,min(43,g.size.height*0.083))
                let height = row*CGFloat(rows.count)+CGFloat(max(0,rows.count-1))*3+8 + (controller.floating ? 23:0)
                let low = max(0,(g.size.width-width)/2), high = max(0,g.size.height-height)
                let x = controller.floating ? min(low,max(-low,offset.width+drag.width)):0
                let y = controller.floating ? min(0,max(-high,offset.height+drag.height)):0
                VStack(spacing:3) {
                    if controller.floating {
                        Capsule().fill(.secondary).frame(width:40,height:4)
                            .frame(maxWidth:.infinity,minHeight:20)
                            .contentShape(Rectangle())
                            .gesture(DragGesture(minimumDistance:1,coordinateSpace:.global)
                                .updating($drag){value,state,_ in state=value.translation}
                                .onEnded{v in
                                    offset.width=min(low,max(-low,offset.width+v.translation.width))
                                    offset.height=min(0,max(-high,offset.height+v.translation.height))
                                })
                            .accessibilityLabel("移动悬浮键盘")
                    }
                    ForEach(Array(rows.enumerated()),id:\.offset) { entry in
                        GeometryReader{line in
                            let usable=max(0,line.size.width-CGFloat(entry.element.count-1)*3)
                            let units=entry.element.reduce(CGFloat(0)){$0+keyWeight($1)}
                            HStack(spacing:3) {
                                ForEach(entry.element,id:\.self) { item in
                                    let title = name(item), on = item == 20 ? controller.capsLocked:controller.modifiers.contains(item)
                                    Group{
                                        if [16,17,18,20,91].contains(item) || item < 0 {
                                            Button {
                                                if item == -1 { controller.page = 1-controller.page }
                                                else if item == -2 { controller.closeKeyboard() }
                                                else if item == 20 {controller.toggleCaps()}
                                                else { controller.toggleModifier(item) }
                                            } label:{
                                                Text(title).font(.system(size:12,weight:.semibold))
                                                    .minimumScaleFactor(0.6).lineLimit(1)
                                                    .frame(maxWidth:.infinity,maxHeight:.infinity)
                                            }.buttonStyle(GDeskKeyboardPressStyle(active:on))
                                            .accessibilityAddTraits(on ? .isSelected:[])
                                        } else {
                                            GDeskHeldKey(controller:controller,vk:item,title:title)
                                        }
                                    }.frame(width:usable*keyWeight(item)/max(1,units),height:row)
                                }
                            }
                        }.frame(height:row)
                    }
                }
                .padding(4)
                .frame(width:width)
                .background(.regularMaterial,in:RoundedRectangle(cornerRadius:controller.floating ? 12:5))
                .shadow(radius:controller.floating ? 4:0)
                // Actual docked accessory coverage, not window or host viewport.
                .background{
                    GeometryReader{reader in
                        Color.clear.preference(key:GDeskDockedKeyboardHeight.self,value:controller.floating ? 0:reader.size.height+safeInsets.bottom)
                            .allowsHitTesting(false)
                    }
                }
                .position(x:g.size.width/2+x,y:g.size.height-height/2+y)
            }
        }.padding(EdgeInsets(top:safeInsets.top,leading:safeInsets.left,bottom:safeInsets.bottom,trailing:safeInsets.right))
        .onPreferenceChange(GDeskDockedKeyboardHeight.self){controller.setComputerKeyboardOcclusion($0)}
        .onDisappear{controller.setComputerKeyboardOcclusion(0)}
    }
    private var rows:[[Int]] {
        if controller.page == 0 {
            return [[27,49,50,51,52,53,54,55,56,57,48,8],
                    [9,81,87,69,82,84,89,85,73,79,80],
                    [20,65,83,68,70,71,72,74,75,76,13],
                    [16,90,88,67,86,66,78,77,188,190,191],
                    [17,18,91,32,37,38,40,39,-1,-2]]
        }
        return [[27,112,113,114,115,116,117],
                [118,119,120,121,122,123],
                [36,35,33,34,45,46,8],
                [20,189,187,192,219,221,220,186,222,13],
                [17,16,18,91,32,37,38,40,39,-1,-2]]
    }
    private func keyWeight(_ key:Int)->CGFloat{
        switch key{case 32:return 2.8;case 9,13,16,20,8,-1,-2:return 1.4;default:return 1}
    }
    private func name(_ k:Int)->String {
        let labels:[Int:String] = [-1:controller.page == 0 ? "Fn":"ABC",-2:"收起",8:"⌫",9:"Tab",13:"↵",16:"⇧",20:"Caps",17:"Ctrl",18:controller.isMac ? "⌥":"Alt",91:controller.isMac ? "⌘":"Win",27:"Esc",32:"空格",33:"PgUp",34:"PgDn",35:"End",36:"Home",37:"←",38:"↑",39:"→",40:"↓",45:"Ins",46:"Del",186:";",187:"=",188:",",189:"-",190:".",191:"/",192:"\u{60}",219:"[",220:"\\",221:"]",222:"'"]
        if let label = labels[k] { return label }
        if (112...123).contains(k) { return "F\(k-111)" }
        return Unicode.Scalar(k).map(String.init) ?? "?"
    }
}

private struct GDeskKeyboardPressStyle:ButtonStyle{
    let active:Bool
    func makeBody(configuration:Configuration)->some View{
        configuration.label
            .background(configuration.isPressed ? Color.accentColor : active ? Color.accentColor.opacity(0.55):Color.secondary.opacity(0.15),in:RoundedRectangle(cornerRadius:5))
            .scaleEffect(configuration.isPressed ? 0.94:1)
            .animation(.easeOut(duration:0.07),value:configuration.isPressed)
    }
}

private struct GDeskHeldKey:UIViewRepresentable {
    let controller:GDeskInteractionController
    let vk:Int
    let title:String
    func makeUIView(context:Context)->NativeKey { NativeKey(frame:.zero) }
    func updateUIView(_ b:NativeKey,context:Context) {
        if b.vk != vk { b.up() }
        b.ctrl = controller; b.vk = vk
        b.setTitle(title,for:.normal); b.accessibilityLabel=title
    }
    static func dismantleUIView(_ b:NativeKey,coordinator:()) { b.up() }
    final class NativeKey:UIButton {
        weak var ctrl:GDeskInteractionController?; var vk = 0
        private var pressed = false
        private var id:String { "onscreen:\(ObjectIdentifier(self))" }
        override init(frame:CGRect) {
            super.init(frame:frame)
            backgroundColor=UIColor.secondarySystemFill; layer.cornerRadius=5
            setTitleColor(.label,for:.normal); titleLabel?.font = .systemFont(ofSize:13,weight:.medium)
            titleLabel?.adjustsFontSizeToFitWidth = true; titleLabel?.minimumScaleFactor=0.65
            setContentCompressionResistancePriority(.defaultLow,for:.horizontal)
            addTarget(self,action:#selector(down),for:.touchDown)
            addTarget(self,action:#selector(up),for:[.touchUpInside,.touchUpOutside,.touchCancel,.touchDragExit])
            isAccessibilityElement=true
        }
        required init?(coder:NSCoder) { nil }
        @objc private func down() {
            guard !pressed, vk>0 else { return }; pressed=true
            backgroundColor=UIColor.systemBlue
            transform=CGAffineTransform(scaleX:0.94,y:0.94)
            UIImpactFeedbackGenerator(style:.light).impactOccurred()
            ctrl?.beginComputerKey(vk,source:id,at:CACurrentMediaTime())
        }
        @objc func up() {
            guard pressed else { return }; pressed=false
            backgroundColor=UIColor.secondarySystemFill;transform = .identity
            ctrl?.endComputerKey(vk,source:id)
        }
        override func accessibilityActivate()->Bool { ctrl?.beginComputerKey(vk,source:id,at:CACurrentMediaTime());ctrl?.endComputerKey(vk,source:id); return true }
        override func sizeThatFits(_ size:CGSize)->CGSize { CGSize(width:10,height:30) }
        override var intrinsicContentSize:CGSize { CGSize(width:1,height:30) }
    }
}
#endif
