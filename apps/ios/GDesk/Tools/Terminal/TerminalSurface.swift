import SwiftUI
import UIKit

/// The normal hardware text/IME path remains UIKit-owned. Only terminal control
/// keys become VT byte sequences. Never consume arrow/return while selecting an
/// IME candidate, and keep Command-key shortcuts with the local OS.
enum TerminalHardwareAction:Equatable {
    case key(TerminalKey,TerminalModifiers)
    case text(String,TerminalModifiers)
    static func route(_ code:UIKeyboardHIDUsage, characters:String, flags:UIKeyModifierFlags, composing:Bool)->Self? {
        guard !composing, !flags.contains(.command) else { return nil }
        var mods=TerminalModifiers()
        if flags.contains(.shift) { mods.insert(.shift) }
        if flags.contains(.alternate) { mods.insert(.alt) }
        if flags.contains(.control) { mods.insert(.control) }
        let special:[UIKeyboardHIDUsage:TerminalKey]=[
            .keyboardUpArrow:.up,.keyboardDownArrow:.down,.keyboardLeftArrow:.left,.keyboardRightArrow:.right,
            .keyboardHome:.home,.keyboardEnd:.end,.keyboardPageUp:.pageUp,.keyboardPageDown:.pageDown,
            .keyboardInsert:.insert,.keyboardDeleteForward:.delete,.keyboardTab:.tab,.keyboardEscape:.escape,
            .keyboardDeleteOrBackspace:.backspace,.keyboardReturnOrEnter:.enter,.keypadEnter:.enter,
            .keyboardF1:.f1,.keyboardF2:.f2,.keyboardF3:.f3,.keyboardF4:.f4,.keyboardF5:.f5,.keyboardF6:.f6,
            .keyboardF7:.f7,.keyboardF8:.f8,.keyboardF9:.f9,.keyboardF10:.f10,.keyboardF11:.f11,.keyboardF12:.f12]
        if let key=special[code] { return .key(key,mods) }
        if !mods.intersection([.control,.alt]).isEmpty, !characters.isEmpty,
           TerminalInput.typed(characters,mods) != nil { return .text(characters,mods) }
        return nil
    }
}

@MainActor final class TerminalIMEView:GDeskIMEView {
    var special:(TerminalHardwareAction)->Void={_ in}
    var offerPaste:(String)->Void={_ in}
    private var handled=Set<ObjectIdentifier>()
    override func pressesBegan(_ presses:Set<UIPress>,with event:UIPressesEvent?) {
        var others=Set<UIPress>()
        for p in presses {
            if let k=p.key, let action=TerminalHardwareAction.route(k.keyCode,characters:k.charactersIgnoringModifiers,
                flags:k.modifierFlags,composing:markedTextRange != nil) {
                handled.insert(ObjectIdentifier(p)); special(action)
            } else { others.insert(p) }
        }
        if !others.isEmpty { super.pressesBegan(others,with:event) }
    }
    override func pressesEnded(_ presses:Set<UIPress>,with event:UIPressesEvent?) {
        let others=Set(presses.filter { handled.remove(ObjectIdentifier($0))==nil })
        if !others.isEmpty { super.pressesEnded(others,with:event) }
    }
    override func pressesCancelled(_ presses:Set<UIPress>,with event:UIPressesEvent?) {
        let others=Set(presses.filter { handled.remove(ObjectIdentifier($0))==nil })
        if !others.isEmpty { super.pressesCancelled(others,with:event) }
    }
    override func resignFirstResponder()->Bool { handled.removeAll(); return super.resignFirstResponder() }
    override func paste(_ sender:Any?) {
        // UIKit completed a user-initiated standard Paste action (including ⌘V).
        // No observation/polling of the system pasteboard, including on foreground.
        if let value=UIPasteboard.general.string { offerPaste(value) }
    }
}

struct TerminalCanvas: UIViewRepresentable {
    @ObservedObject var viewport:TerminalViewport
    let model:TerminalModel, tab:UInt64?, interactive:Bool, fontSize:CGFloat
    let keyboardToken:UInt
    let onKeyboard:(Bool)->Void, onSelect:(String)->Void, onPaste:(String,UInt64)->Void
    func makeUIView(context:Context)->TerminalGridView { TerminalGridView() }
    func updateUIView(_ view:TerminalGridView,context:Context) {
        view.onKeyboard=onKeyboard; view.onSelect=onSelect; view.onPaste=onPaste
        view.attach(model,tab:tab,interactive:interactive,packet:viewport.packet,fontSize:fontSize,keyboardToken:keyboardToken)
    }
    static func dismantleUIView(_ view:TerminalGridView,coordinator:()) { view.teardown() }
}

@MainActor final class TerminalGridView:UIView,UIContextMenuInteractionDelegate {
    private let ime=TerminalIMEView()
    private var tab:UInt64?, packet:TerminalScreenPacket?
    private weak var model:TerminalModel?
    private var interactive=false, keyboardToken:UInt?
    private let padding:CGFloat=6
    private var textSize:CGFloat=0
    private var normal=UIFont.monospacedSystemFont(ofSize:14,weight:.regular)
    private var bold=UIFont.monospacedSystemFont(ofSize:14,weight:.bold)
    private var cell=CGSize(width:8,height:17)
    private var delayedSize:DispatchWorkItem?, lastSize:TerminalGeometry?
    private var panOrigin=0, panLast=0, attached=false
    var onKeyboard:(Bool)->Void={_ in}, onSelect:(String)->Void={_ in}, onPaste:(String,UInt64)->Void={_,_ in}
    static let background=UIColor(red:20/255,green:24/255,blue:31/255,alpha:1)
    override init(frame:CGRect) {
        super.init(frame:frame)
        isOpaque=true; backgroundColor=Self.background; clipsToBounds=true
        isAccessibilityElement=true; accessibilityLabel="终端屏幕"; accessibilityHint="轻点输入，长按选择或复制终端文本。"
        ime.frame=CGRect(x:6,y:6,width:2,height:18); addSubview(ime)
        ime.onText={ [weak self] value in guard let s=self,s.interactive,let id=s.tab else{return}; s.model?.typed(value,tab:id) }
        ime.onBackspace={ [weak self] in guard let s=self,s.interactive,let id=s.tab else{return}; s.model?.key(.backspace,tab:id) }
        ime.onResign={ [weak self] in self?.updateKeyboard(false) }
        ime.special={ [weak self] action in
            guard let s=self,s.interactive,let id=s.tab else{return}
            switch action {
            case let .key(key,mods): s.model?.key(key,tab:id,hardware:mods)
            case let .text(text,mods): s.model?.typed(text,tab:id,hardware:mods)
            }
        }
        ime.offerPaste={ [weak self] text in guard let s=self,s.interactive,let id=s.tab else{return}; s.onPaste(text,id) }
        let tap=UITapGestureRecognizer(target:self,action:#selector(tapped))
        let pan=UIPanGestureRecognizer(target:self,action:#selector(scrolled(_:)))
        pan.allowedScrollTypesMask = .all; addGestureRecognizer(pan); addGestureRecognizer(tap)
        addInteraction(UIContextMenuInteraction(delegate:self))
        NotificationCenter.default.addObserver(self,selector:#selector(backgrounded),
            name:UIApplication.willResignActiveNotification,object:nil)
    }
    required init?(coder:NSCoder){nil}
    func attach(_ model:TerminalModel,tab:UInt64?,interactive:Bool,packet:TerminalScreenPacket?,fontSize:CGFloat,keyboardToken:UInt) {
        attached=true; self.model=model
        let changed = self.tab != tab
        if changed { ime.clearDraft(); lastSize=nil }
        self.tab=tab; self.interactive=interactive; self.packet=packet
        if !interactive && ime.isFirstResponder { _=ime.resignFirstResponder() }
        let size=min(30,UIFontMetrics(forTextStyle:.body).scaledValue(for:fontSize))
        if size != textSize {
            textSize=size; normal=UIFont.monospacedSystemFont(ofSize:size,weight:.regular)
            bold=UIFont.monospacedSystemFont(ofSize:size,weight:.bold)
            cell=CGSize(width:ceil(("M" as NSString).size(withAttributes:[.font:normal]).width*100)/100,height:ceil(normal.lineHeight+1))
            lastSize=nil
        }
        if let prev=self.keyboardToken, prev != keyboardToken {
            if ime.isFirstResponder { _=ime.resignFirstResponder() } else { activateIME() }
        }
        self.keyboardToken=keyboardToken
        if let p=packet {
            ime.frame=CGRect(x:min(max(0,bounds.width-2),padding+CGFloat(p.cursorColumn)*cell.width),
                             y:min(max(0,bounds.height-cell.height),padding+CGFloat(p.cursorRow)*cell.height),
                             width:2,height:cell.height)
        }
        if UIAccessibility.isVoiceOverRunning { accessibilityValue=packet?.visibleText }
        setNeedsDisplay(); scheduleFit()
    }
    private func updateKeyboard(_ shown:Bool) {
        DispatchQueue.main.async { [weak self] in
            guard let self,self.attached,self.ime.isFirstResponder==shown else{return}
            self.onKeyboard(shown)
        }
    }
    private func activateIME() {
        guard interactive,window != nil,!ime.isFirstResponder else{return}
        ime.beginDraft(); if ime.becomeFirstResponder() { updateKeyboard(true) }
    }
    @objc private func tapped(){ activateIME() }
    override func accessibilityActivate()->Bool {activateIME(); return interactive}
    @objc private func backgrounded() { ime.clearDraft(); model?.modifiers=[]; _=ime.resignFirstResponder() }
    func teardown() { attached=false; delayedSize?.cancel(); _=ime.resignFirstResponder(); ime.clearDraft(); model=nil }
    override func layoutSubviews() { super.layoutSubviews(); scheduleFit() }
    private func scheduleFit() {
        guard attached, bounds.width>0,bounds.height>0,cell.width>0 else{return}
        let next=TerminalGeometry(size:bounds.size,cell:cell,padding:padding)
        guard next != lastSize else{return}
        lastSize=next; delayedSize?.cancel()
        let work=DispatchWorkItem { [weak self] in guard let s=self,s.attached else{return}; s.model?.fit(next) }
        delayedSize=work; DispatchQueue.main.asyncAfter(deadline:.now()+0.075,execute:work)
    }
    @objc private func scrolled(_ pan:UIPanGestureRecognizer) {
        guard let id=tab,interactive else{return}
        if pan.state == .began { panOrigin=packet?.scrollback ?? 0; panLast=panOrigin }
        if pan.state == .began || pan.state == .changed || pan.state == .ended {
            let offset=min(4000,max(0,panOrigin+Int(pan.translation(in:self).y/cell.height)))
            if offset != panLast { panLast=offset;model?.scroll(offset,to:id) }
        }
    }
    func contextMenuInteraction(_ interaction:UIContextMenuInteraction,configurationForMenuAtLocation location:CGPoint)->UIContextMenuConfiguration? {
        guard let p=packet else{return nil}
        let line=p.text(at:Int(floor((location.y-padding)/cell.height)))
        let text=p.visibleText
        return UIContextMenuConfiguration(identifier:nil,previewProvider:nil){[weak self] _ in
            var actions=[UIMenuElement]()
            if !line.isEmpty { actions.append(UIAction(title:"复制这一行",image:UIImage(systemName:"doc.on.doc")){_ in UIPasteboard.general.string=line}) }
            if !text.isEmpty { actions.append(UIAction(title:"选择终端文本",image:UIImage(systemName:"selection.pin.in.out")){[weak self] _ in self?.onSelect(text)}) }
            return UIMenu(title:"",children:actions)
        }
    }
    private func color(_ a:UInt32)->UIColor {
        UIColor(red:CGFloat((a>>16)&255)/255,green:CGFloat((a>>8)&255)/255,blue:CGFloat(a&255)/255,alpha:CGFloat((a>>24)&255)/255)
    }
    override func draw(_ rect:CGRect) {
        guard let ctx=UIGraphicsGetCurrentContext(),let p=packet else{return}
        let h=cell.height,w=cell.width
        ctx.saveGState(); defer{ctx.restoreGState()}
        ctx.clip(to:bounds.insetBy(dx:padding,dy:0))
        let rowCount=min(p.rows,max(0,Int(ceil((bounds.height-padding)/h))))
        for r in 0..<rowCount {
            let y=padding+CGFloat(r)*h
            for span in p.lines[r] {
                let x=padding+CGFloat(span.column)*w
                if x>=bounds.width-padding {break}
                let cells=min(p.columns-span.column,span.cells)
                let width=CGFloat(cells)*w
                if span.background != 0xff14181f {
                    ctx.setFillColor(color(span.background).cgColor)
                    ctx.fill(CGRect(x:x,y:y,width:width,height:h))
                }
                let fg=color(span.foreground)
                let attr:[NSAttributedString.Key:Any]=[.font:(span.style & 1 != 0 ? bold : normal),
                    .foregroundColor:fg,.ligature:0,.kern:0]
                if span.text.utf8.allSatisfy({ $0 < 128 }) || span.style & 4 != 0 {
                    (span.text as NSString).draw(at:CGPoint(x:x,y:y),withAttributes:attr)
                } else {
                    for (i,c) in span.text.prefix(cells).enumerated() {
                        (String(c) as NSString).draw(at:CGPoint(x:x+CGFloat(i)*w,y:y),withAttributes:attr)
                    }
                }
                if span.style & 2 != 0 {ctx.setFillColor(fg.cgColor);ctx.fill(CGRect(x:x,y:y+h-2,width:width,height:1))}
            }
        }
        if interactive && p.cursorVisible {
            ctx.setFillColor(UIColor.systemTeal.withAlphaComponent(0.46).cgColor)
            ctx.fill(CGRect(x:padding+CGFloat(p.cursorColumn)*w,y:padding+CGFloat(p.cursorRow)*h,width:w,height:h))
        }
    }
}
