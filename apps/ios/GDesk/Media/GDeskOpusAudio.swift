import Foundation
import AVFAudio
import AudioToolbox

/// One complete RFC 6716 packet (not Ogg). QUIC's 4-byte datagram sequence
/// prefix has already been validated and stripped by the native transport.
final class GDeskOpusDecoder {
    let pcm: AVAudioFormat
    private let opus: AVAudioFormat
    private let converter: AVAudioConverter
    init() throws {
        var input = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatOpus,
            mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 480, mBytesPerFrame: 0,
            mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
        guard let opus = AVAudioFormat(streamDescription: &input),
              let pcm = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 2, interleaved: false),
              let converter = AVAudioConverter(from: opus, to: pcm) else { throw GDeskMediaError("系统 Opus 解码器不可用") }
        self.opus = opus; self.pcm = pcm; self.converter = converter
        converter.primeMethod = .none
    }
    func decode(_ packet: Data) throws -> AVAudioPCMBuffer? {
        guard (1...1096).contains(packet.count) else { throw GDeskMediaError("Opus 包长度无效") }
        let compressed = AVAudioCompressedBuffer(format: opus, packetCapacity: 1, maximumPacketSize: packet.count)
        packet.copyBytes(to: compressed.data.assumingMemoryBound(to: UInt8.self), count: packet.count)
        compressed.byteLength = UInt32(packet.count)
        compressed.packetCount = 1
        compressed.packetDescriptions?.pointee = AudioStreamPacketDescription(mStartOffset: 0, mVariableFramesInPacket: 480, mDataByteSize: UInt32(packet.count))
        guard let buffer = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: 480) else { throw GDeskMediaError("无法分配音频缓冲区") }
        final class Supply: @unchecked Sendable {
            var sent = false
            let input: AVAudioCompressedBuffer
            init(_ input: AVAudioCompressedBuffer) { self.input = input }
        }
        let supply = Supply(compressed)
        var error: NSError?
        let result = converter.convert(to: buffer, error: &error) { _, status in
            if supply.sent { status.pointee = .noDataNow; return nil }
            supply.sent = true; status.pointee = .haveData; return supply.input
        }
        if result == .error { throw error ?? GDeskMediaError("Opus 解码失败") }
        return buffer.frameLength > 0 ? buffer : nil
    }
}

/// Access only on the dedicated serial audio queue. Completions return to
/// that queue with their generation, never adjusting a replacement graph.
final class GDeskAudioOutput: @unchecked Sendable {
    private let queue: DispatchQueue
    private var decoder: GDeskOpusDecoder?
    private var engine: AVAudioEngine?
    private var player: AVAudioPlayerNode?
    private var epoch: UInt64 = 0
    private var scheduled = 0
    private var retryAfter: UInt64 = 0
    #if os(iOS)
    private var active = false
    #endif
    init(queue: DispatchQueue) { self.queue = queue }

    func reset() {
        epoch &+= 1; scheduled = 0
        player?.stop(); engine?.stop(); player = nil; engine = nil; decoder = nil
        #if os(iOS)
        if active {
            try? AVAudioSession.sharedInstance().setActive(false, options: [.notifyOthersOnDeactivation])
            active = false
        }
        #endif
        retryAfter = 0
    }
    func play(_ packet: Data) throws {
        let now = DispatchTime.now().uptimeNanoseconds
        guard now >= retryAfter else { return }
        if engine?.isRunning != true {
            reset()
            do {
                let codec = try GDeskOpusDecoder()
                #if os(iOS)
                let session = AVAudioSession.sharedInstance()
                try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
                try session.setActive(true)
                active = true
                #endif
                let graph = AVAudioEngine(), node = AVAudioPlayerNode()
                graph.attach(node); graph.connect(node, to: graph.mainMixerNode, format: codec.pcm)
                graph.prepare()
                try graph.start()
                node.play()
                decoder = codec; engine = graph; player = node
            } catch {
                reset(); retryAfter = now + 1_000_000_000; throw error
            }
        }
        // Bound the playout lead to 8 x 10 ms. If the output stalls, skip
        // playout, not Opus decoding, so its prediction state stays current.
        guard let buffer = try decoder?.decode(packet), let player, scheduled < 8 else { return }
        scheduled += 1
        let stamp = epoch
        player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
            guard let self else { return }
            self.queue.async { [weak self] in
                if let self, self.epoch == stamp { self.scheduled = max(0,self.scheduled-1) }
            }
        }
    }
}
