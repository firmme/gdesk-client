import Foundation
import CoreGraphics

// Android and the desktop hosts use Windows virtual-key numbers, *including* on macOS.
// Command is Meta (91), not Control (17). Do not rewrite the user's actual shortcuts.
enum GDeskPointerMode: String, CaseIterable { case direct, trackpad }

enum GDeskCursorGeometry {
    static let size:CGFloat = 16
    static let arrowScale:CGFloat = size/21
    static let lineScale:CGFloat = size/18
    static func arrowDirection(at point:CGPoint,visible:CGRect)->CGSize {
        CGSize(width:point.x+15*arrowScale>visible.maxX ? -arrowScale:arrowScale,
               height:point.y+size>visible.maxY ? -arrowScale:arrowScale)
    }
}
enum GDeskInputTextPart: Equatable { case text(String), key(Int) }

struct GDeskInputWire {
    var sequence: UInt64 = 0
    var epoch: UInt64 = 0
    var singleApp = false
    static func position(_ p: CGPoint) -> (Int, Int) {
        func n(_ x: CGFloat) -> Int { x.isFinite ? Int((min(1, max(0, x)) * 65535).rounded()) : 0 }
        return (n(p.x), n(p.y))
    }
    mutating func point(_ p: CGPoint) -> String {
        sequence &+= 1
        let (x,y) = Self.position(p)
        return #"{"seq":\#(sequence),"x":\#(x),"y":\#(y)}"#
    }
    func scope(_ value: String) -> String? {
        guard singleApp else { return value }
        guard epoch != 0 else { return nil }
        return #"{"AppScoped":{"epoch":\#(epoch),"action":\#(value)}}"#
    }
    static func textParts(_ value: String) -> [GDeskInputTextPart] {
        var parts = [GDeskInputTextPart](), buf = "", units = 0, cr = false
        func flush() { if !buf.isEmpty { parts.append(.text(buf)); buf = ""; units = 0 } }
        for s in value.unicodeScalars {
            if cr && s.value == 10 { cr = false; continue }
            cr = s.value == 13
            if CharacterSet.controlCharacters.contains(s) {
                switch s.value {
                case 9,10,13: flush(); parts.append(.key(s.value == 9 ? 9 : 13))
                default: break
                }
            } else {
                let count = s.value > 0xffff ? 2 : 1
                if units + count > 256 { flush() }
                buf.unicodeScalars.append(s); units += count
            }
        }
        flush(); return parts
    }
    static func string(_ value: String) -> String? {
        (try? JSONEncoder().encode(value)).flatMap { String(data:$0,encoding:.utf8) }
    }
    static func virtualKey(hid: Int, mac: Bool) -> Int? {
        switch hid {
        case 4...29: return 65 + hid - 4
        case 30...38: return 49 + hid - 30
        case 39: return 48
        case 40,88: return 13
        case 41: return 27
        case 42: return 8
        case 43: return 9
        case 44: return 32
        case 45: return 189
        case 46: return 187
        case 47: return 219
        case 48: return 221
        case 49,50,100: return 220
        case 51: return 186
        case 52: return 222
        case 53: return 192
        case 54: return 188
        case 55: return 190
        case 56: return 191
        case 57: return mac ? nil : 20
        case 58...69: return 112 + hid - 58
        case 70: return mac ? nil : 44
        case 71: return mac ? nil : 145
        case 72: return mac ? nil : 19
        case 73: return mac ? nil : 45
        case 74: return 36
        case 75: return 33
        case 76: return 46
        case 77: return 35
        case 78: return 34
        case 79: return 39
        case 80: return 37
        case 81: return 40
        case 82: return 38
        case 83: return mac ? nil : 144
        case 84: return 111
        case 85: return 106
        case 86: return 109
        case 87: return 107
        case 89...97: return 97 + hid - 89
        case 98: return 96
        case 99: return 110
        case 224,228: return 17
        case 225,229: return 16
        case 226,230: return 18
        case 227,231: return 91
        default: return nil
        }
    }
    static func repeats(_ key: Int) -> Bool {
        switch key { case 8,9,32...40,46,48...57,65...90,186...192,219...222: return true; default: return false }
    }
}

/// Local presentation only. The remote desktop/application viewport always uses
/// the stable session stage size independently of zoom, pan and keyboard overlays.
enum GDeskCanvasLayout:String,CaseIterable,Identifiable {
    case adaptive,fillHeight,fit,pixel
    static let visibleCases:[Self]=[.pixel,.fit]
    var id:Self{self}
    var title:String{switch self{case .adaptive:"自动（竖屏铺满）";case .fillHeight:"铺满区域（跟随指针）";case .fit:"适应屏幕";case .pixel:"1:1"}}
}

/// Publish all three coordinates together. Metal can draw directly into its
/// native-sized stage drawable with this exact rect, instead of magnifying a
/// previously letterboxed/rasterized view. Origin is UIKit top-left.
struct GDeskCameraPresentation:Equatable {
    let stage:CGSize
    let source:CGSize
    let rect:CGRect
}
struct GDeskCamera {
    var stage = CGSize.zero, source = CGSize.zero
    private(set) var raster = CGSize.zero
    private(set) var pointScale:CGFloat=1
    private(set) var layout=GDeskCanvasLayout.fit
    private(set) var bottomOcclusion:CGFloat=0
    private var preKeyboardPan:CGSize?
    private var preFloatingFocusPan:CGSize?
    private var keepKeyboardAnchor=false
    private(set) var userAdjustedZoom=false
    var zoom: CGFloat = 1
    var pan = CGSize.zero
    var fitScale:CGFloat {
        guard stage.width.isFinite,stage.height.isFinite,source.width.isFinite,source.height.isFinite,
              stage.width>0,stage.height>0,source.width>0,source.height>0 else{return 0}
        return min(stage.width/source.width,stage.height/source.height)
    }
    private var preferredZoom:CGFloat{
        if layout == .pixel,fitScale>0,source.width>0,source.height>0{
            let pixels = raster.width>0 && raster.height>0 ? raster:source
            return min(pixels.width/source.width,pixels.height/source.height)/max(1,pointScale)/fitScale
        }
        guard (layout == .fillHeight || (layout == .adaptive && stage.height>stage.width && source.width>=source.height)),fitScale>0 else{return 1}
        // Aspect cover: fill height for a wide desktop on a portrait phone,
        // and fill width too when a narrow source meets a wide landscape stage.
        // Uniform scaling only; crop/scroll whichever axis overflows.
        // Bound pathological aspect ratios while covering ordinary ultrawide desktops.
        let cover=max(stage.height/source.height,stage.width/source.width)
        return min(24,max(1,cover/fitScale))
    }
    var rect: CGRect {
        guard fitScale>0 else{return .zero}
        let scale=fitScale*zoom,w=source.width*scale,h=source.height*scale
        return CGRect(x:(stage.width-w)/2+pan.width,y:verticalBase(h)+pan.height,width:w,height:h)
    }
    // Preserve the normal full-stage position when the keyboard does not
    // overlap the picture. Otherwise move only to the keyboard's top edge.
    private func verticalBase(_ imageHeight:CGFloat)->CGFloat{
        let natural=(stage.height-imageHeight)/2
        guard bottomOcclusion>0 else{return natural}
        // Even when the image is taller than the unobscured area (landscape
        // or a full-height app), align its bottom with the keyboard initially.
        // The visible crop remains pannable, rather than shrinking the image.
        return min(natural,visibleBottom-imageHeight-(preKeyboardPan?.height ?? 0))
    }
    var presentation:GDeskCameraPresentation{GDeskCameraPresentation(stage:stage,source:source,rect:rect)}
    var visibleBottom:CGFloat{max(0,stage.height-bottomOcclusion)}
    func sameProjection(stage:CGSize,source:CGSize)->Bool{
        guard stage==self.stage,source.width>0,source.height>0,self.source.width>0,self.source.height>0 else{return false}
        let a=source.width/source.height,b=self.source.width/self.source.height
        return a.isFinite && b.isFinite && abs(a-b)<=max(a,b)*0.001
    }
    mutating func configure(stage: CGSize, source: CGSize, raster:CGSize?=nil, pointScale:CGFloat=1) {
        let nextRaster=raster ?? source
        let nextScale=pointScale.isFinite ? max(1,pointScale):1
        guard stage != self.stage || source != self.source || nextRaster != self.raster || nextScale != self.pointScale else { return }
        let retained=sameProjection(stage:stage,source:source)
        let pixelChanged=layout == .pixel && (nextRaster != self.raster || nextScale != self.pointScale || !retained)
        self.stage=stage;self.source=source;self.raster=nextRaster;self.pointScale=nextScale
        bottomOcclusion=min(max(0,bottomOcclusion),max(0,stage.height-1))
        if retained && !(pixelChanged && !userAdjustedZoom){constrain()}
        else{preKeyboardPan=nil;preFloatingFocusPan=nil;reset()}
    }
    mutating func setLayout(_ value:GDeskCanvasLayout){
        if layout != value{layout=value;reset()}
    }
    // Keyboard avoidance and relative-cursor movement are not manual zoom.
    var needsDefaultFit:Bool{layout == .fillHeight || (userAdjustedZoom && abs(zoom-preferredZoom)>0.005)}
    mutating func restoreDefaultFit(){if layout != .pixel{layout = .fit};reset()}
    private mutating func reset(){
        zoom=preferredZoom;pan = .zero;userAdjustedZoom=false;preFloatingFocusPan=nil
        if bottomOcclusion>0{preKeyboardPan = .zero}
        constrain()
    }
    func normalized(_ p: CGPoint, clamp: Bool) -> CGPoint? {
        let r = rect
        guard r.width > 0, r.height > 0, p.x.isFinite, p.y.isFinite else { return nil }
        let x = (p.x-r.minX)/r.width, y = (p.y-r.minY)/r.height
        if !clamp && (!(0...1).contains(x) || !(0...1).contains(y) || p.y>visibleBottom) { return nil }
        return CGPoint(x:min(1,max(0,x)), y:min(1,max(0,y)))
    }
    func projected(_ point:CGPoint)->CGPoint{
        let r=rect
        return CGPoint(x:r.minX+r.width*point.x,y:r.minY+r.height*point.y)
    }
    private var panLimits:(CGFloat,CGFloat,CGFloat){
        let r=rect
        let lx=max(0,(r.width-stage.width)/2)
        let base=verticalBase(r.height)
        if keepKeyboardAnchor && bottomOcclusion>0 {
            let original=(stage.height-r.height)/2+(preKeyboardPan?.height ?? 0)
            let bottom=visibleBottom-r.height
            // Also allow the pre-keyboard transform when the focused edit
            // is already visible, even if another part of the picture
            // overlaps the keyboard.
            return(lx,min(original,bottom)-base,max(max(0,original),bottom)-base)
        }
        guard r.height>visibleBottom else{return(lx,0,0)}
        return(lx,visibleBottom-r.height-base,-base)
    }
    mutating func constrain() {
        guard rect.width>0,rect.height>0 else{pan = .zero;return}
        let (lx,loY,hiY)=panLimits
        pan.width=max(-lx,min(lx,pan.width));pan.height=max(loY,min(hiY,pan.height))
    }
    mutating func setBottomOcclusion(_ points:CGFloat,keeping anchor:CGPoint?=nil){
        guard points.isFinite else{return}
        let next=min(max(0,points),max(0,stage.height-1))
        if next==bottomOcclusion{return}
        let before=rect
        if bottomOcclusion==0 && next>0{preKeyboardPan=preFloatingFocusPan ?? pan;preFloatingFocusPan=nil}
        if next==0,let saved=preKeyboardPan{pan=saved;preKeyboardPan=nil}
        bottomOcclusion=next
        keepKeyboardAnchor=next>0 && anchor != nil && before.height>visibleBottom
        if keepKeyboardAnchor,let anchor,anchor.y.isFinite {
            // If the whole portrait app cannot fit above the IME without
            // scaling, keep the last interaction visible and move the
            // original camera only as far as required. Preserve top content
            // if the active input was already in the visible region.
            let margin=min(24,visibleBottom/4)
            let desired=min(before.minY,visibleBottom-margin-before.height*min(1,max(0,anchor.y)))
            pan.height=desired-verticalBase(before.height)
        }
        // No resize or double translation; rect adjusts only pixels that
        // are actually covered by the docked keyboard.
        constrain()
    }
    // Focus rectangles are normalized to the original captured image.
    // No change to zoom, stage, remote DPI or negotiated viewport.
    @discardableResult mutating func revealInputFocus(_ focus:CGRect, initial:Bool)->Bool {
        guard rect.width>0,rect.height>0,visibleBottom>1,
              focus.minX.isFinite,focus.minY.isFinite,
              focus.maxX<=1,focus.maxY<=1,focus.minX>=0,focus.minY>=0,
              focus.width>0,focus.height>0 else{return false}
        let previous=pan
        if initial && bottomOcclusion==0 && preFloatingFocusPan==nil{preFloatingFocusPan=pan}
        if bottomOcclusion>0 {
            let h=rect.height
            keepKeyboardAnchor=h>visibleBottom
            if initial,let saved=preKeyboardPan {
                pan.width=saved.width
                if !keepKeyboardAnchor {pan.height=0}
                else if focus.height*h <= max(0,visibleBottom-24) {
                    pan.height=(stage.height-h)/2+saved.height-verticalBase(h)
                }
                // A broad editable-area bound is not a precise caret. Keep
                // ordinary keyboard avoidance rather than exposing less of
                // a large editor when the actual insertion point is unknown.
            }
            // Only prioritize the focused crop if the image is really taller
            // than the available height. Otherwise ordinary avoidance keeps
            // the complete picture visible, regardless of the caret.
            if !keepKeyboardAnchor {pan.height=0}
            constrain()
        }
        let r=rect
        let x0=r.minX+focus.minX*r.width,x1=r.minX+focus.maxX*r.width
        let y0=r.minY+focus.minY*r.height,y1=r.minY+focus.maxY*r.height
        func delta(_ lo:CGFloat,_ hi:CGFloat,_ visible:CGFloat)->CGFloat{
            let margin=min(12,visible/6)
            if hi-lo>visible-2*margin {
                if hi<margin{return margin-hi}
                if lo>visible-margin{return visible-margin-lo}
                return 0
            }
            if lo<0{return margin-lo}
            if hi>visible{return visible-margin-hi}
            return 0
        }
        pan.width+=delta(x0,x1,stage.width)
        if bottomOcclusion==0 || r.height>visibleBottom {pan.height+=delta(y0,y1,visibleBottom)}
        constrain()
        return pan != previous
    }

    @discardableResult mutating func fallbackInputFocus(keeping anchor:CGPoint?)->Bool {
        let before=rect,occlusion=bottomOcclusion
        if occlusion>0 {
            setBottomOcclusion(0)
            setBottomOcclusion(occlusion,keeping:anchor)
        }else{_ = finishFloatingFocus()}
        return before != rect
    }
    @discardableResult mutating func finishFloatingFocus()->Bool{
        guard let saved=preFloatingFocusPan else{return false}
        let before=pan;preFloatingFocusPan=nil;pan=saved;constrain()
        return pan != before
    }

    /// True only when a user drags a relative virtual cursor. Absolute taps and
    /// physical pointers use normalized() without modifying the camera.
    @discardableResult mutating func reveal(_ point:CGPoint)->Bool {
        guard rect.width>0,rect.height>0,point.x.isFinite,point.y.isFinite else{return false}
        let prior=pan,p=projected(point)
        // Keep a small edge margin only where there is real content overflow.
        let mx=min(24,stage.width/4),my=min(24,visibleBottom/4)
        if p.x<mx{pan.width+=mx-p.x}
        else if p.x>stage.width-mx{pan.width+=stage.width-mx-p.x}
        if p.y<my{pan.height+=my-p.y}
        else if p.y>visibleBottom-my{pan.height+=visibleBottom-my-p.y}
        constrain()
        return pan != prior
    }
    func canPan(horizontal:Bool,mode:GDeskPointerMode)->Bool{
        let (lx,loY,hiY)=panLimits
        let overflow=horizontal ? lx>0.5 : hiY-loY>1
        // Default height fill is not an intentional pinch. Keep ordinary
        // two-finger remote scrolling in trackpad mode; a direct-touch user
        // needs two-finger pan to reach the cropped portion without clicking it.
        if mode == .direct && userAdjustedZoom && abs(zoom-preferredZoom)>0.005 { return true }
        return overflow && (userAdjustedZoom || (mode == .direct && layout != .fit))
    }
    mutating func pinch(first: CGPoint, now: CGPoint, ratio: CGFloat) {
        guard ratio.isFinite,ratio>0,first.x.isFinite,first.y.isFinite,now.x.isFinite,now.y.isFinite else{return}
        let before=rect
        let z=min(max(6,preferredZoom*2),max(min(1,preferredZoom),zoom*ratio))
        if abs(z-zoom)>0.0001{userAdjustedZoom=true}
        zoom=z
        let w=source.width*fitScale*z,h=source.height*fitScale*z
        guard before.width>0,before.height>0 else{constrain();return}
        pan.width=now.x-(stage.width-w)/2-(first.x-before.minX)*w/before.width
        pan.height=now.y-verticalBase(h)-(first.y-before.minY)*h/before.height
        constrain()
    }
}
