import SwiftUI
import MetalKit
import CoreImage
import QuartzCore

struct GDeskAspectFit {
    /// This same rectangle defines the input viewport. Do not use device DPI
    /// or the entire bounds for absolute mouse coordinates when letterboxed.
    static func rect(_ content: CGSize, in bounds: CGRect) -> CGRect {
        guard content.width > 0, content.height > 0, bounds.width > 0, bounds.height > 0 else { return .zero }
        let k = min(bounds.width/content.width,bounds.height/content.height)
        let w = content.width*k, h = content.height*k
        return CGRect(x:bounds.midX-w/2,y:bounds.midY-h/2,width:w,height:h)
    }
    /// Align the final raster rectangle to texture pixels. A one-to-one
    /// decoded image with odd-width letterboxing must not be half-pixel
    /// translated and blurred by an otherwise unnecessary filter pass.
    static func rasterRect(_ content:CGSize,in bounds:CGRect)->CGRect {
        let r=rect(content,in:bounds)
        guard !r.isEmpty else{return .zero}
        let width=min(bounds.width,max(1,r.width.rounded())),height=min(bounds.height,max(1,r.height.rounded()))
        return CGRect(x:min(bounds.maxX-width,max(bounds.minX,r.minX.rounded())),
                      y:min(bounds.maxY-height,max(bounds.minY,r.minY.rounded())),width:width,height:height)
    }
}

/// Convert the same top-left local camera rectangle used by touch/mouse
/// coordinates into the Metal texture's bottom-left pixel coordinates. Unlike
/// scaling a previously fit-sized MTKView, this rasterizes the original
/// decoded pixels directly at the selected magnification and pan.
struct GDeskDrawablePlacement:Equatable {
    let rect:CGRect,stage:CGSize,source:CGSize
    func pixelRect(texture:CGSize,display:CGSize)->CGRect?{
        guard texture.width>0,texture.height>0,stage.width>0,stage.height>0,
            source.width>0,source.height>0,display.width>0,display.height>0,
            rect.width>0,rect.height>0,[rect.minX,rect.minY,rect.width,rect.height,stage.width,stage.height].allSatisfy({$0.isFinite})
        else{return nil}
        // Avoid applying a stale viewport immediately on a source/orientation change.
        let ratio=(source.width/source.height)/(display.width/display.height)
        guard ratio.isFinite,abs(ratio-1)<0.025 else{return nil}
        let sx=texture.width/stage.width,sy=texture.height/stage.height
        let width=(rect.width*sx).rounded(),height=(rect.height*sy).rounded()
        guard width>0,height>0,width<=max(texture.width,texture.height)*64,
              height<=max(texture.width,texture.height)*64 else{return nil}
        return CGRect(x:(rect.minX*sx).rounded(),y:(texture.height-rect.maxY*sy).rounded(),width:width,height:height)
    }
}

/// Converts the hardware CVPixelBuffer directly on Metal. No CGImage,
/// CPU readback, thumbnail compression or per-frame SwiftUI state update.
final class GDeskMetalPainter {
    let queue: MTLCommandQueue
    private let context: CIContext
    private let color = CGColorSpace(name: CGColorSpace.sRGB)!
    init?(_ device: MTLDevice) {
        guard let queue = device.makeCommandQueue(maxCommandBufferCount: 3) else { return nil }
        self.queue = queue
        context = CIContext(mtlCommandQueue: queue, options: [.cacheIntermediates:false])
    }
    func render(_ frame: GDeskVideoFrame?, texture: MTLTexture, command: MTLCommandBuffer, target: CGRect? = nil) {
        let bounds = CGRect(x:0,y:0,width:texture.width,height:texture.height)
        var result = CIImage(color: .black).cropped(to: bounds)
        if let frame {
            let source = CIImage(cvPixelBuffer: frame.pixels)
            let aperture = source.extent.intersection(frame.cleanAperture)
            let crop = aperture.isEmpty || aperture.isNull ? source.extent : aperture
            if !crop.isEmpty {
                let target = target ?? GDeskAspectFit.rasterRect(frame.displaySize,in:bounds)
                let sx = target.width/crop.width, sy = target.height/crop.height
                let transform = CGAffineTransform(a:sx, b:0, c:0, d:sy, tx:target.minX-crop.minX*sx, ty:target.minY-crop.minY*sy)
                result = source.cropped(to:crop).transformed(by:transform).composited(over:result).cropped(to:bounds)
            }
        }
        context.render(result,to:texture,commandBuffer:command,bounds:bounds,colorSpace:color)
    }
}

#if canImport(UIKit)
/// MTKView starts with zero frame inside SwiftUI. Fix its render target
/// after UIKit supplies the actual scene/window scale and layout, including
/// iPad presentation/window resizing. Do not derive scale from image DPI.
final class GDeskRetinaMetalView: MTKView {
    override func didMoveToWindow(){super.didMoveToWindow();syncDrawable()}
    override func layoutSubviews(){super.layoutSubviews();syncDrawable()}
    func syncDrawable(){
        guard let screen=window?.screen, bounds.width>0,bounds.height>0 else{return}
        let scale=traitCollection.displayScale>0 ? traitCollection.displayScale:screen.scale
        guard scale.isFinite,scale>0 else{return}
        if contentScaleFactor != scale {contentScaleFactor=scale}
        let size=CGSize(width:(bounds.width*scale).rounded(),height:(bounds.height*scale).rounded())
        if drawableSize != size{drawableSize=size;setNeedsDisplay()}
    }
}
#endif

@MainActor
final class GDeskMetalDriver: NSObject, MTKViewDelegate {
    private var painter: GDeskMetalPainter?
    private weak var view: MTKView?
    private var observation: UUID?
    private let slots = DispatchSemaphore(value: 2)
    private var needsRetry = false
    private var placement:GDeskDrawablePlacement?
    let pipeline: GDeskMediaPipeline
    init(_ pipeline: GDeskMediaPipeline) { self.pipeline = pipeline }
    func mount() -> MTKView {
        let device = MTLCreateSystemDefaultDevice()
        #if canImport(UIKit)
        let v = GDeskRetinaMetalView(frame:.zero,device:device)
        #else
        let v = MTKView(frame:.zero,device:device)
        #endif
        self.view = v
        painter = device.flatMap { GDeskMetalPainter($0) }
        v.colorPixelFormat = .bgra8Unorm
        v.clearColor = MTLClearColorMake(0,0,0,1)
        v.framebufferOnly = false
        v.isPaused = true; v.enableSetNeedsDisplay = true; v.autoResizeDrawable = true
        #if canImport(UIKit)
        v.autoResizeDrawable = false // explicit Retina target after scene layout
        v.isOpaque = true; v.backgroundColor = .black; v.isUserInteractionEnabled = false
        #endif
        (v.layer as? CAMetalLayer)?.colorspace = CGColorSpace(name: CGColorSpace.sRGB)
        v.delegate = self
        observation = pipeline.observeDraw { [weak self] in
            guard let self else { return }
            #if canImport(UIKit)
            // The pipeline has already coalesced decoded frames into one
            // main-queue callback. Submit the newest one before the next
            // display deadline instead of waiting for a UIKit invalidation.
            if let view = self.view, view.window != nil, self.painter != nil,
               self.pipeline.isDecodingContinuously() {
                view.draw()
                return
            }
            #endif
            self.redraw()
        }
        return v
    }
    func unmount() {
        if let id = observation { pipeline.removeDrawObserver(id) }
        observation = nil; view?.delegate = nil; view = nil
    }
    func updatePlacement(_ value:GDeskDrawablePlacement?) {
        guard placement != value else{return}
        placement=value;redraw()
    }
    private func redraw() {
        guard let view else { return }
        if painter == nil { pipeline.presentationFailed("Metal 渲染器不可用"); return }
        #if canImport(UIKit)
        view.setNeedsDisplay()
        #else
        view.needsDisplay = true
        #endif
    }
    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        // Keyboard / rotation / window resize: repaint the retained decoded
        // surface with the new transform, without resetting the VT session.
        redraw()
    }
    func draw(in view: MTKView) {
        guard let painter, view.drawableSize.width > 0, view.drawableSize.height > 0 else { return }
        guard slots.wait(timeout:.now()) == .success else { needsRetry = true; return }
        guard let drawable = view.currentDrawable, let command = painter.queue.makeCommandBuffer() else { slots.signal(); return }
        let frame = pipeline.frameForDisplay()
        let textureSize=CGSize(width:drawable.texture.width,height:drawable.texture.height)
        let bounds=CGRect(origin:.zero,size:textureSize)
        let selected=frame.map { frame -> CGRect in
            if let placement,abs(placement.stage.width-view.bounds.width)<1.0,abs(placement.stage.height-view.bounds.height)<1.0,
               let rect=placement.pixelRect(texture:textureSize,display:frame.displaySize){return rect}
            return GDeskAspectFit.rasterRect(frame.displaySize,in:bounds)
        }
        let rendered=selected.flatMap { rect -> CGSize? in
            let clipped=rect.intersection(bounds)
            return clipped.isNull || clipped.isEmpty ? nil:clipped.size
        } ?? .zero
        let magnification=frame.flatMap { frame -> Double? in
            guard let rect=selected else{return nil}
            let crop=frame.cleanAperture.isEmpty ? frame.displaySize:frame.cleanAperture.size
            guard crop.width>0,crop.height>0 else{return nil}
            return Double(max(rect.width/crop.width,rect.height/crop.height))
        }
        pipeline.recordDrawable(textureSize,content:rendered,magnification:magnification,frame:frame)
        painter.render(frame,texture:drawable.texture,command:command,target:selected)
        let usable=frame != nil && rendered.width>0 && rendered.height>0 && view.window != nil
        #if !targetEnvironment(simulator)
        if usable,let frame {
            drawable.addPresentedHandler { [weak pipeline] drawable in
                let time = drawable.presentedTime
                if time > 0 && time.isFinite {
                    pipeline?.didPresent(frame, at: UInt64(time * 1e9))
                }
            }
        }
        #endif
        let slots = self.slots
        command.addCompletedHandler { [weak self, weak pipeline] buffer in
            slots.signal()
            if buffer.status == .completed,usable,let frame {
                pipeline?.didRenderToDrawable(frame)
                #if targetEnvironment(simulator)
                // The Simulator SDK does not expose MTLDrawable's presentedTime.
                // Only simulator statistics may use GPU completion as a proxy.
                pipeline?.didPresent(frame)
                #endif
            }
            if buffer.status == .error, let f = frame { pipeline?.presentationFailed("Metal 呈现失败",handle:f.handle,generation:f.generation) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.needsRetry else { return }; self.needsRetry = false; self.redraw()
            }
        }
        command.present(drawable); command.commit()
    }
}

#if canImport(UIKit)
struct GDeskVideoSurface: UIViewRepresentable {
    let pipeline: GDeskMediaPipeline
    var placement:GDeskDrawablePlacement? = nil
    func makeCoordinator() -> GDeskMetalDriver { GDeskMetalDriver(pipeline) }
    func makeUIView(context: Context) -> MTKView { context.coordinator.mount() }
    func updateUIView(_ uiView: MTKView, context: Context) {
        (uiView as? GDeskRetinaMetalView)?.syncDrawable()
        context.coordinator.updatePlacement(placement)
    }
    static func dismantleUIView(_ uiView: MTKView, coordinator: GDeskMetalDriver) { coordinator.unmount() }
}
#endif
