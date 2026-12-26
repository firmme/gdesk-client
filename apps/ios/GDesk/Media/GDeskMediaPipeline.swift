import Foundation
import CoreVideo

struct GDeskMediaSnapshot {
    var handle: UInt64 = 0, generation: UInt64 = 0
    var received = 0, decoded = 0, presented = 0, stale = 0, decoderCreations = 0
    var videoQueueHighWater = 0, audioQueueDrops = 0
    var displaySize = CGSize.zero
    var decodedPixelSize = CGSize.zero, drawablePixelSize = CGSize.zero, renderedPixelSize = CGSize.zero
    var rasterMagnification:Double?
    var firstDecodedMS: Double?, firstPresentedMS: Double?, switchPresentedMS: Double?
    var firstDisplayReadyMS:Double?, readyGeneration:UInt64?
    var decodeFPS = 0.0, presentedFPS = 0.0, presentedIntervalP95MS = 0.0, videoMbps = 0.0
    var audioError: String?
    #if targetEnvironment(simulator)
    let presentationMetricLabel = "GPU 完成（模拟器）"
    #else
    let presentationMetricLabel = "实际呈现"
    #endif
}

/// Successful rendering to an actual display drawable in this generation.
struct GDeskDisplayReady:Equatable,Sendable {
    let handle:UInt64,generation:UInt64
    let displaySize:CGSize
}

// CVPixelBuffer is retained and strictly read-only after VT produces it.
struct GDeskVideoFrame: @unchecked Sendable {
    let handle: UInt64, generation: UInt64, serial: UInt64
    let pixels: CVPixelBuffer
    let displaySize: CGSize, cleanAperture: CGRect
}

/// FFI calls are serialized but control/UI calls need not be. The lock only
/// protects stamps, a single latest decoded image and small counters. VT and
/// the audio graph live on different queues; a blocked drawable cannot stall QUIC.
final class GDeskMediaPipeline: @unchecked Sendable {
    typealias Decoded = (UInt64, UInt64) -> Void
    private let onDecoded: Decoded, onFirstPresented: Decoded, onDisplayReady:Decoded
    private let onFailure: (UInt64, String) -> Void
    private let lock = NSLock()
    private let video = DispatchQueue(label: "gdesk.ios.video.decode", qos: .userInteractive)
    private let audio = DispatchQueue(label: "gdesk.ios.audio.decode", qos: .userInitiated)
    private let codec = GDeskH264Decoder()
    private let audioOut: GDeskAudioOutput

    private var stats = GDeskMediaSnapshot()
    private var opened = false, terminated = false, firstPresented = false
    private var newest: GDeskVideoFrame?
    private var ready:GDeskDisplayReady?
    private var serial: UInt64 = 0, lastPresented: UInt64 = 0, beganAt: UInt64 = 0, streamAt: UInt64 = 0
    private var switchAt: UInt64?
    private enum VideoJob {
        case reset
        case format(UInt64, UInt64, Data)
        case frame(UInt64, UInt64, Data, UInt64)
    }
    private var videoJobs = [VideoJob](), pumping = false
    private var audioPending = 0, audioEpoch: UInt64 = 0, audioEnabled = true
    private var drawPending = false, observer: (UUID, @MainActor () -> Void)?
    private var decodeTimes = [UInt64](), presentTimes = [UInt64]()
    private var videoBytes: [(UInt64,Int)] = []
    private static var now: UInt64 { DispatchTime.now().uptimeNanoseconds }
    private func ms(_ start: UInt64, _ end: UInt64) -> Double { end >= start ? Double(end-start)/1e6 : 0 }
    private func locked<T>(_ fn: () -> T) -> T { lock.lock(); defer { lock.unlock() }; return fn() }

    init(onDecoded: @escaping Decoded, onFirstPresented: @escaping Decoded = { _,_ in },
         onDisplayReady: @escaping Decoded = { _,_ in },
         onFailure: @escaping (UInt64, String) -> Void) {
        self.onDecoded = onDecoded; self.onFirstPresented = onFirstPresented
        self.onDisplayReady=onDisplayReady; self.onFailure = onFailure
        audioOut = GDeskAudioOutput(queue: audio)
    }

    deinit {
        video.async { [codec] in codec.close() }
        audio.async { [audioOut] in audioOut.reset() }
    }
    func begin(handle: UInt64) {
        guard handle != 0 else { return }
        locked {
            if stats.handle == handle { return }
            stats = GDeskMediaSnapshot(); stats.handle = handle; beganAt = Self.now
            resetVideoLocked(); switchAt = nil; resetAudioLocked()
            videoJobs = [.reset]; pumpVideoLocked()
        }
    }

    func end(handle: UInt64) {
        locked {
            guard handle != 0, stats.handle == handle else { return }
            stats.handle = 0; resetVideoLocked(); switchAt = nil; resetAudioLocked()
            videoJobs = [.reset]; pumpVideoLocked()
        }
    }

    /// The coordinator may have logged in long before the user tapped a device.
    /// Start click-to-first-frame latency at that tap rather than account login.
    func markConnectRequested(handle: UInt64) {
        locked {
            guard handle != 0, stats.handle == handle, !opened else { return }
            beganAt = Self.now; stats.firstDecodedMS = nil; stats.firstPresentedMS = nil; stats.firstDisplayReadyMS=nil
        }
    }

    /// Optional: mark the user's tap to measure tap-to-new-drawable, instead
    /// of using the stream header as an approximation. No decoder reset here.
    func markSwitchRequested(handle: UInt64) {
        locked { if stats.handle == handle, handle != 0 { switchAt = Self.now } }
    }

    private func resetVideoLocked() {
        // Coalesce stale jobs before they reach VT. Preserve a scheduled
        // cross-session reset, but never queue old compressed frames behind
        // a rotation or a burst of hot-switch operations.
        videoJobs.removeAll { if case .reset = $0 { return false }; return true }
        opened = false; terminated = false; firstPresented = false
        ready=nil; stats.readyGeneration=nil
        newest = nil; stats.displaySize = .zero; stats.decodedPixelSize = .zero; stats.renderedPixelSize = .zero; stats.rasterMagnification=nil; lastPresented = 0
        decodeTimes.removeAll(keepingCapacity: true); presentTimes.removeAll(keepingCapacity: true)
        videoBytes.removeAll(keepingCapacity: true)
        signalDrawLocked()
    }
    private func resetAudioLocked() {
        audioEpoch &+= 1
        audio.async { [audioOut] in audioOut.reset() }
    }
    func setAudioEnabled(_ enabled: Bool) {
        locked { guard audioEnabled != enabled else { return }; audioEnabled = enabled; resetAudioLocked() }
    }

    /// Media callback takes an owned Data (not a no-copy view of a Rust slice).
    func receive(handle: UInt64, generation gen: UInt64, event: String, payload: Data) {
        if event == "closed" { end(handle: handle); return }
        if event == "audio" { acceptAudio(handle, payload); return }
        if event == "hot-app" || event == "hot-desktop" || event == "app-parked" || event == "app-unlock-desktop" || event == "app-locked" {
            locked {
                guard stats.handle == handle, handle != 0 else { return }
                resetVideoLocked(); resetAudioLocked()
            }
            return
        }
        if event.hasPrefix("video ") {
            let p = event.split(separator: " ")
            let good = p.count >= 6 && UInt64(p[1]) == gen && gen > 0 && payload.count <= 65_536 &&
                p[2...3].allSatisfy { Int($0).map { (1...4096).contains($0) } == true } &&
                p[4...5].allSatisfy { Int($0).map { $0 > 0 && $0 <= 131_072 } == true }
            var report: String?
            locked {
                guard handle != 0, stats.handle == handle else { return }
                guard gen > stats.generation else { stats.stale += 1; return }
                resetVideoLocked(); streamAt = Self.now; stats.generation = gen
                if !good { terminated = true; report = "视频格式声明无效"; return }
                opened = true
                videoJobs.append(.format(handle,gen,payload)); pumpVideoLocked()
            }
            if let report { onFailure(handle,report) }
            return
        }
        guard event == "frame" else { return }
        let receivedAt = Self.now
        var report: String?
        locked {
            guard handle != 0, stats.handle == handle, opened, !terminated, gen == stats.generation else {
                stats.stale += 1; return
            }
            // Host flow control caps the live stream at 3 + 1 AMF drain frame.
            // Never throw away a P frame and continue decoding its dependents.
            guard !payload.isEmpty, payload.count <= 4_194_304, videoJobs.count < 8 else {
                terminated = true; ready=nil; stats.readyGeneration=nil; newest = nil; signalDrawLocked()
                report = "视频队列或数据超出上限，请重新连接"; return
            }
            stats.received += 1
            if videoBytes.count >= 240 { videoBytes.removeFirst() }
            videoBytes.append((receivedAt,payload.count))
            videoJobs.append(.frame(handle,gen,payload,receivedAt))
            stats.videoQueueHighWater = max(stats.videoQueueHighWater,videoJobs.count)
            pumpVideoLocked()
        }
        if let report { onFailure(handle,report) }
    }

    private func pumpVideoLocked() {
        guard !pumping else { return }
        pumping = true
        video.async { [weak self] in self?.pumpVideo() }
    }
    private func pumpVideo() {
        while let job = locked({ () -> VideoJob? in
            guard !videoJobs.isEmpty else { pumping = false; return nil }
            return videoJobs.removeFirst()
        }) {
            autoreleasepool {
                switch job {
                case .reset: codec.close()
                case .format(let h,let g,let config):
                    guard accepts(h,g) else { return }
                    do { try codec.startStream(config) } catch { fail(h,g,"\(error)") }
                case .frame(let h,let g,let payload,let ts):
                    guard accepts(h,g) else { return }
                    do {
                        try codec.decode(payload,at:ts) { [weak self] pixels,size,aperture in
                            self?.decoded(h,g,pixels,size,aperture)
                        }
                    } catch { fail(h,g,"\(error)") }
                }
            }
        }
    }
    private func accepts(_ h: UInt64,_ g: UInt64) -> Bool {
        locked { h != 0 && h == stats.handle && g == stats.generation && opened && !terminated }
    }
    func presentationFailed(_ message: String, handle: UInt64? = nil, generation: UInt64? = nil) {
        let active = locked { (stats.handle,stats.generation) }
        fail(handle ?? active.0,generation ?? active.1,message)
    }
    private func fail(_ h: UInt64,_ g: UInt64,_ text: String) {
        let report = locked {
            guard h == stats.handle, g == stats.generation, opened, !terminated else { return false }
            terminated = true; ready=nil; stats.readyGeneration=nil; newest = nil; signalDrawLocked(); return true
        }
        if report { onFailure(h,text) }
    }
    private func decoded(_ h: UInt64,_ g: UInt64,_ pixels: CVPixelBuffer,_ display: CGSize,_ aperture: CGRect) {
        let ok = locked {
            guard stats.handle == h, stats.generation == g, opened, !terminated else { return false }
            let now = Self.now
            serial &+= 1; stats.decoded += 1; stats.decoderCreations = codec.creations; stats.displaySize = display
            stats.decodedPixelSize = CGSize(width:CVPixelBufferGetWidth(pixels),height:CVPixelBufferGetHeight(pixels))
            if stats.firstDecodedMS == nil { stats.firstDecodedMS = ms(beganAt,now) }
            Self.stamp(&decodeTimes,now)
            newest = GDeskVideoFrame(handle:h,generation:g,serial:serial,pixels:pixels,displaySize:display,cleanAperture:aperture)
            signalDrawLocked(); return true
        }
        // ACK each actual output, not merely the first; the host releases exactly
        // one backpressure credit per byte. The bridge validates handle/generation.
        if ok { onDecoded(h,g) }
    }
    private func acceptAudio(_ h: UInt64, _ bytes: Data) {
        locked {
            guard h != 0, stats.handle == h, audioEnabled, (1...1096).contains(bytes.count) else { return }
            guard audioPending < 8 else { stats.audioQueueDrops += 1; return }
            let stamp = audioEpoch; audioPending += 1
            audio.async { [weak self] in
                guard let self else { return }
                defer { self.locked { self.audioPending -= 1 } }
                guard self.locked({ self.audioEpoch == stamp && self.stats.handle == h && self.audioEnabled }) else { return }
                do { try self.audioOut.play(bytes) }
                catch {
                    self.locked { if self.stats.handle == h && self.audioEpoch == stamp { self.stats.audioError = String(describing:error) } }
                }
            }
        }
    }

    @MainActor func observeDraw(_ action: @escaping @MainActor () -> Void) -> UUID {
        let id = UUID()
        locked { observer = (id,action); signalDrawLocked() }
        return id
    }
    @MainActor func removeDrawObserver(_ id: UUID) {
        locked { if observer?.0 == id { observer = nil } }
    }
    private func signalDrawLocked() {
        guard observer != nil, !drawPending else { return }
        drawPending = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let draw = self.locked { self.drawPending = false; return self.observer?.1 }
            draw?()
        }
    }
    // Keep UIKit's normal redraw path for isolated updates and initial layout.
    func isDecodingContinuously() -> Bool {
        locked {
            guard newest != nil, decodeTimes.count >= 3 else { return false }
            let start = decodeTimes[decodeTimes.count - 3]
            let now = Self.now
            return now >= start && now - start <= 100_000_000
        }
    }
    func frameForDisplay() -> GDeskVideoFrame? { locked { newest } }
    private func noteReadyLocked(_ frame:GDeskVideoFrame)->Bool{
        guard frame.handle != 0,stats.handle==frame.handle,opened,!terminated,
              stats.generation==frame.generation,ready==nil else{return false}
        ready=GDeskDisplayReady(handle:frame.handle,generation:frame.generation,displaySize:frame.displaySize)
        stats.readyGeneration=frame.generation
        if stats.firstDisplayReadyMS==nil{stats.firstDisplayReadyMS=ms(beganAt,Self.now)}
        return true
    }
    /// The GPU completed a render to an attached display drawable, scheduled
    /// for presentation. This is the UI readiness fallback on real devices too:
    /// a missing/zero presentedTime must not leave a visible picture loading.
    /// NEVER use this for physical display-present timing statistics.
    func didRenderToDrawable(_ frame:GDeskVideoFrame){
        let first=locked{noteReadyLocked(frame)}
        if first{onDisplayReady(frame.handle,frame.generation)}
    }
    func displayReady(handle:UInt64,generation:UInt64)->GDeskDisplayReady?{
        locked {
            guard handle != 0,stats.handle==handle,stats.generation==generation,opened,!terminated else{return nil}
            return ready
        }
    }
    func hasCurrentFailure(handle:UInt64)->Bool{
        locked{handle != 0 && stats.handle==handle && terminated}
    }
    /// Device telemetry uses the actual positive CAMetalDrawable presentedTime.
    /// The Simulator uses a separately-labelled GPU completion proxy. This
    /// measurement is independent from didRenderToDrawable UI readiness.
    func didPresent(_ frame: GDeskVideoFrame, at presentedNS: UInt64? = nil) {
        let result = locked { () -> (Bool,Bool) in
            guard stats.handle == frame.handle, opened, !terminated, stats.generation == frame.generation, frame.serial > lastPresented else { return (false,false) }
            let becameReady=noteReadyLocked(frame)
            lastPresented = frame.serial; stats.presented += 1
            // CAMetalDrawable timestamps use the host uptime clock. A busy
            // callback queue can report several vsyncs in a single burst.
            let now = presentedNS ?? Self.now
            Self.stamp(&presentTimes,now)
            guard !firstPresented else { return (becameReady,false) }
            firstPresented = true
            if stats.firstPresentedMS == nil { stats.firstPresentedMS = ms(beganAt,now) }
            stats.switchPresentedMS = ms(switchAt ?? streamAt,now); switchAt = nil
            return (becameReady,true)
        }
        if result.0{onDisplayReady(frame.handle,frame.generation)}
        if result.1{onFirstPresented(frame.handle,frame.generation)}
    }
    private static func stamp(_ times: inout [UInt64], _ now: UInt64) {
        if times.count >= 180 { times.removeFirst() }
        times.append(now)
    }
    /// Report the real allocated Metal texture, not the UIKit point size
    /// or announced remote header. No pixel readback is needed.
    func recordDrawable(_ size:CGSize, content:CGSize, magnification:Double?, frame:GDeskVideoFrame?) {
        locked {
            stats.drawablePixelSize = size
            if let frame, frame.handle==stats.handle,frame.generation==stats.generation {
                stats.renderedPixelSize = content;stats.rasterMagnification=magnification
            } else if frame==nil {stats.renderedPixelSize = .zero;stats.rasterMagnification=nil}
        }
    }
    func snapshot() -> GDeskMediaSnapshot {
        locked {
            let now = Self.now
            var s = stats
            func fps(_ times: [UInt64]) -> Double {
                let last = times.filter { now >= $0 && now-$0 <= 1_000_000_000 }
                guard let a = last.first, let b = last.last, b > a, last.count >= 2 else { return 0 }
                return Double(last.count-1)*1e9/Double(b-a)
            }
            s.decodeFPS = fps(decodeTimes); s.presentedFPS = fps(presentTimes)
            s.videoMbps = Double(videoBytes.lazy.filter { now >= $0.0 && now-$0.0 <= 1_000_000_000 }.reduce(0) { $0+$1.1 }) * 8e-6
            let intervals = zip(presentTimes,presentTimes.dropFirst()).map { ms($0.0,$0.1) }.sorted()
            if !intervals.isEmpty { s.presentedIntervalP95MS = intervals[Int(ceil(Double(intervals.count)*0.95))-1] }
            return s
        }
    }
}
