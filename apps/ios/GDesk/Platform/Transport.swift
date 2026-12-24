import Foundation

// All pointer memory is borrowed from Rust for this call only. The callback never destroys
// a handle, touches UIKit, or sends frame data to the main run loop.
private let deskEvent: @convention(c) (UnsafeMutableRawPointer?,UInt64,UInt64,UnsafePointer<UInt8>?,Int,UnsafePointer<UInt8>?,Int)->Void = { context,h,g,key,n,buffer,m in
    guard let context, let key, h != 0, n > 0, n <= 4*1024*1024, m >= 0, m <= 32*1024*1024 else { return }
    let event=String(decoding:UnsafeBufferPointer(start:key,count:n),as:UTF8.self)
    let data=(m>0 && buffer != nil) ? Data(bytes:buffer!,count:m) : Data()
    Unmanaged<DeskTransport>.fromOpaque(context).takeUnretainedValue().receive(h,g,event,data)
}

final class DeskTransport: @unchecked Sendable {
    struct Failure: LocalizedError { let reason: String; var errorDescription:String? {reason} }
    typealias Sink = @Sendable (UInt64,UInt64,String,Data)->Void
    private let lock=NSLock()
    private let cleanup=DispatchQueue(label:"fun.gblg.gdesk.ios.bridge.release",qos:.utility)
    private var current: UInt64=0, retained: UnsafeMutableRawPointer?
    private let sink: Sink
    init(sink:@escaping Sink) {self.sink=sink}
    func prepare(device:String) throws -> UInt64 {
        try prepare(device:device,seed:DeskIdentity.seed())
    }
    #if DEBUG
    func prepareOfflineFixture(device:String)throws->UInt64 {
        try prepare(device:device,seed:Data((0..<32).map{_ in UInt8.random(in:0...255)}))
    }
    #endif
    private func prepare(device:String,seed:Data)throws->UInt64{
        guard gdesk_ios_abi_version() == 1,seed.count==32 else { throw Failure(reason:"客户端和连接组件版本不匹配。") }
        let name=Array(device.utf8)
        lock.lock(); defer{lock.unlock()}
        guard current==0 else {throw Failure(reason:"已有正在运行的连接。")}
        let ctx=Unmanaged.passRetained(self).toOpaque()
        let h:UInt64=seed.withUnsafeBytes { bytes in name.withUnsafeBufferPointer { name in
            gdesk_ios_create(bytes.bindMemory(to:UInt8.self).baseAddress,bytes.count,name.baseAddress,name.count,deskEvent,ctx)
        }}
        guard h != 0 else {Unmanaged<DeskTransport>.fromOpaque(ctx).release();throw Failure(reason:"无法创建设备连接。")}
        current=h; retained=ctx; return h
    }
    func start(_ h:UInt64)->Bool { gdesk_ios_start(h)==0 }
    func valid(_ h:UInt64)->Bool { lock.lock(); defer{lock.unlock()}; return h != 0 && h==current }
    // Same handle-validation/event entry as the actual C callback; a debug
    // app-hosted test may feed offline wire fixtures into an unstarted handle.
    func receive(_ h:UInt64,_ g:UInt64,_ event:String,_ data:Data) {
        if valid(h) {sink(h,g,event,data)}
    }
    @discardableResult func command(_ h:UInt64,_ value:String)->Bool {
        guard valid(h), !value.isEmpty else {return false}
        return Array(value.utf8).withUnsafeBufferPointer { gdesk_ios_send(h,$0.baseAddress,$0.count)==0 }
    }
    func clipboard(_ h:UInt64,_ kind:Int32,_ data:Data)->Bool {
        guard valid(h) else {return false}
        return data.withUnsafeBytes{gdesk_ios_clipboard(h,kind,$0.bindMemory(to:UInt8.self).baseAddress,$0.count)==0}
    }
    /// stop is independent of the frame/input queue. Release the context only after the Rust
    /// worker has joined. This lets a blocked QUIC reader unwind without blocking UI dismissal.
    func close(_ h:UInt64, completion:@escaping @Sendable ()->Void) {
        lock.lock()
        guard current==h,h != 0,let ctx=retained else{lock.unlock(); completion();return}
        current=0; retained=nil
        let ctxValue=UInt(bitPattern:ctx)
        lock.unlock()
        _=gdesk_ios_stop(h)
        cleanup.async {
            _=gdesk_ios_destroy(h)
            if let ptr=UnsafeMutableRawPointer(bitPattern:ctxValue){Unmanaged<DeskTransport>.fromOpaque(ptr).release()}
            completion()
        }
    }
}
