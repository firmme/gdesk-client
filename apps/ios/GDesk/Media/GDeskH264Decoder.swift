import Foundation
import CoreMedia
import CoreVideo
import VideoToolbox

struct GDeskMediaError: Error, CustomStringConvertible {
    let description: String
    init(_ text: String) { description = text }
}

/// Rust's NUT reader has already split the stream into access units. Do not
/// feed the NUT container, or assume that each NAL is a complete video frame.
enum GDeskAnnexB {
    struct NAL { let range: Range<Int>; let type: UInt8 }
    static func units(_ bytes: Data) throws -> [NAL] {
        guard !bytes.isEmpty, bytes.count <= 4_194_304 else { throw GDeskMediaError("H.264 帧长度无效") }
        return try bytes.withUnsafeBytes { (raw: UnsafeRawBufferPointer) -> [NAL] in
            let src = raw.bindMemory(to: UInt8.self)
            var list = [NAL](), start: Int?, zeros = 0
            func finish(_ end: Int) throws {
                guard let start else { return }
                guard end > start, list.count < 2048, src[start] & 0x80 == 0 else { throw GDeskMediaError("无效的 Annex B 单元") }
                let type = src[start] & 31
                guard (1...23).contains(type) else { throw GDeskMediaError("不支持的 H.264 单元类型") }
                list.append(NAL(range: start..<end, type: type))
            }
            for i in src.indices {
                let b = src[i]
                if b == 0 { zeros += 1; continue }
                if b == 1, zeros >= 2 {
                    try finish(i - zeros)
                    start = i + 1
                } else if start == nil { throw GDeskMediaError("缺少 Annex B 起始码") }
                zeros = 0
            }
            try finish(src.count - zeros)
            guard !list.isEmpty else { throw GDeskMediaError("空 Annex B 单元") }
            return list
        }
    }

    struct Sets: Equatable {
        var sps: [Data] = []
        var pps: [Data] = []
        var complete: Bool { !sps.isEmpty && !pps.isEmpty }
        mutating func update(_ bytes: Data, _ nals: [NAL]) {
            // An in-band IDR may repeat just one kind; keep the other kind.
            for type: UInt8 in [7, 8] {
                let found = nals.filter { $0.type == type }.map { n -> Data in
                    let offset = bytes.startIndex
                    return bytes.subdata(in: (offset+n.range.lowerBound)..<(offset+n.range.upperBound))
                }
                if !found.isEmpty { if type == 7 { sps = found } else { pps = found } }
            }
        }
        func makeFormat() throws -> CMVideoFormatDescription {
            let all = sps + pps
            guard complete, all.count <= 64, all.allSatisfy({ $0.count <= 65_535 }) else { throw GDeskMediaError("缺少或无效的 SPS/PPS") }
            // NSData owns stable storage for the duration of the synchronous CM call.
            let holders = all.map { $0 as NSData }
            let pointers = holders.map { $0.bytes.assumingMemoryBound(to: UInt8.self) }
            let sizes = holders.map(\.length)
            var out: CMVideoFormatDescription?
            let rc = withExtendedLifetime(holders) {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: kCFAllocatorDefault,
                    parameterSetCount: all.count, parameterSetPointers: pointers, parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4, formatDescriptionOut: &out)
            }
            guard rc == noErr, let out else { throw GDeskMediaError("解析 SPS/PPS 失败 (\(rc))") }
            let dims = CMVideoFormatDescriptionGetDimensions(out)
            guard dims.width > 0, dims.height > 0, dims.width <= 4096, dims.height <= 4096 else {
                throw GDeskMediaError("视频尺寸超出协议范围")
            }
            return out
        }
    }

    static func sample(_ bytes: Data, _ nals: [NAL], _ format: CMVideoFormatDescription, _ pts: CMTime) throws -> CMSampleBuffer {
        let payload = nals.filter { $0.type != 7 && $0.type != 8 && $0.type != 9 }
        let size = payload.reduce(0) { $0 + 4 + $1.range.count }
        guard size > 4 else { throw GDeskMediaError("缺少视频帧") }
        var block: CMBlockBuffer?
        let rc = CMBlockBufferCreateWithMemoryBlock(allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: size,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0, dataLength: size,
            flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block)
        guard rc == noErr, let block else { throw GDeskMediaError("无法分配解码缓冲区 (\(rc))") }
        var dst: UnsafeMutablePointer<Int8>?
        var contiguous = 0
        let found = CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: &contiguous, totalLengthOut: nil, dataPointerOut: &dst)
        guard found == noErr, contiguous >= size, let dst else { throw GDeskMediaError("无效的解码缓冲区") }
        bytes.withUnsafeBytes { raw in
            let base = raw.baseAddress!
            var out = UnsafeMutableRawPointer(dst)
            for n in payload {
                var length = UInt32(n.range.count).bigEndian
                withUnsafeBytes(of: &length) { out.copyMemory(from: $0.baseAddress!, byteCount: 4) }
                out += 4
                out.copyMemory(from: base.advanced(by: n.range.lowerBound), byteCount: n.range.count)
                out += n.range.count
            }
        }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: pts, decodeTimeStamp: .invalid)
        var n = size, sample: CMSampleBuffer?
        let s = CMSampleBufferCreateReady(allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
            sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
            sampleSizeEntryCount: 1, sampleSizeArray: &n, sampleBufferOut: &sample)
        guard s == noErr, let sample else { throw GDeskMediaError("构造视频帧失败 (\(s))") }
        return sample
    }
}

/// One serial consumer. Low-delay, no temporal reordering: even a single IDR
/// on a motionless desktop must emit a decoded ACK without needing another AU.
final class GDeskH264Decoder: @unchecked Sendable {
    private var sets = GDeskAnnexB.Sets()
    private var activeSets: GDeskAnnexB.Sets?
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var needsIDR = true
    private(set) var creations = 0
    private(set) var displaySize = CGSize.zero
    private(set) var cleanAperture = CGRect.zero

    deinit { close() }
    func close() {
        if let session { VTDecompressionSessionInvalidate(session) }
        session = nil; format = nil; activeSets = nil
        sets = .init(); needsIDR = true; displaySize = .zero; cleanAperture = .zero
    }
    func startStream(_ configuration: Data) throws {
        needsIDR = true
        sets = .init()
        if !configuration.isEmpty {
            let nals = try GDeskAnnexB.units(configuration)
            sets.update(configuration, nals)
        }
    }
    func decode(_ bytes: Data, at timestamp: UInt64, output: @escaping (CVPixelBuffer, CGSize, CGRect) -> Void) throws {
        let nals = try GDeskAnnexB.units(bytes)
        let hasSlices = nals.contains { (1...5).contains($0.type) }, idr = nals.contains { $0.type == 5 }
        sets.update(bytes,nals)
        guard hasSlices else { return } // config-only, never ACK it as a picture
        guard !needsIDR || idr else { throw GDeskMediaError("新视频流未从关键帧开始") }
        if session == nil || format == nil || activeSets != sets {
            guard idr else { throw GDeskMediaError("视频格式变更缺少关键帧") }
            let newFormat = try sets.makeFormat()
            if let current = session, !VTDecompressionSessionCanAcceptFormatDescription(current, formatDescription: newFormat) {
                VTDecompressionSessionInvalidate(current); session = nil
            }
            if session == nil {
                let attrs: [CFString: Any] = [
                    kCVPixelBufferMetalCompatibilityKey: true, kCVPixelBufferIOSurfacePropertiesKey: [:] as [String: Any]
                ]
                let rc = VTDecompressionSessionCreate(allocator: kCFAllocatorDefault, formatDescription: newFormat,
                    decoderSpecification: nil, imageBufferAttributes: attrs as CFDictionary, outputCallback: nil, decompressionSessionOut: &session)
                guard rc == noErr, let session else { throw GDeskMediaError("创建 H.264 解码器失败 (\(rc))") }
                VTSessionSetProperty(session, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
                creations += 1
            }
            format = newFormat; activeSets = sets
            displaySize = CMVideoFormatDescriptionGetPresentationDimensions(newFormat, usePixelAspectRatio: true, useCleanAperture: true)
            cleanAperture = CMVideoFormatDescriptionGetCleanAperture(newFormat, originIsAtTopLeft: false)
        }
        guard let session, let format else { throw GDeskMediaError("解码器未就绪") }
        let pts = CMTime(value: CMTimeValue(clamping: timestamp), timescale: 1_000_000_000)
        let sample = try GDeskAnnexB.sample(bytes, nals, format, pts)
        // Both flags clear: VT guarantees that the output callback has run by return.
        final class ResultBox: @unchecked Sendable { var status: OSStatus?; var buffer: CVPixelBuffer? }
        let result = ResultBox()
        let rc = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [], infoFlagsOut: nil) { rc, flags, image, _, _ in
            result.status = rc
            if rc == noErr, !flags.contains(.frameDropped) { result.buffer = image }
        }
        guard rc == noErr, result.status == noErr, let image = result.buffer else {
            throw GDeskMediaError("H.264 帧未解码 (\(rc)/\(String(describing: result.status)))")
        }
        needsIDR = false
        output(image, displaySize, cleanAperture)
    }
}
