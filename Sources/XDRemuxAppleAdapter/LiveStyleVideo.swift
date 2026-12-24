import AVFoundation
import AudioToolbox
import CoreImage
import Foundation
import VideoToolbox

struct LiveStyleVideoFacts: Encodable {
    let trackId: Int32
    let width: Int
    let height: Int
    let frames: [Time]
    let end: Time
    let aac: [AACFormat]
    let matteWidth: Int?
    let matteHeight: Int?
    let personMattePath: String?
    let skinMattePath: String?
    let skyMattePath: String?
    let faces: [[LiveStyleFaceObservation]]?
    let visionSeconds: Double
    let visionRequestSeconds: [String: Double]

    struct AACFormat: Encodable {
        let trackId: Int32
        let framesPerPacket: UInt32
        let channelCount: UInt32
    }

    struct Time: Encodable {
        let value: Int64
        let timescale: Int32

        init(_ time: CMTime) {
            value = time.value
            timescale = time.timescale
        }
    }
}

// Keep HLG in the decoder's 10-bit video-range format until Core Image
// renders the requested canvas. Expanding a 3840x3360 frame to RGBAHalf in
// AVAssetReader first would materialize another 98 MiB for every observation.
private func liveVideoReaderOutput(_ track: AVAssetTrack) -> AVAssetReaderTrackOutput {
    var format = kCVPixelFormatType_64RGBAHalf
    if track.formatDescriptions.count == 1, let raw = track.formatDescriptions.first,
       let info = CMFormatDescriptionGetExtensions(raw as! CMFormatDescription) as? [String: Any],
       info[kCMFormatDescriptionExtension_TransferFunction as String] as? String == AVVideoTransferFunction_ITU_R_2100_HLG,
       info[kCMFormatDescriptionExtension_ColorPrimaries as String] as? String == AVVideoColorPrimaries_ITU_R_2020,
       info[kCMFormatDescriptionExtension_YCbCrMatrix as String] as? String == AVVideoYCbCrMatrix_ITU_R_2020,
       info[kCMFormatDescriptionExtension_FullRangeVideo as String] as? Bool != true {
        format = kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
    }
    liveVideoTrace("select decoder output pixelFormat=0x\(String(format, radix: 16)) descCount=\(track.formatDescriptions.count)")
    let output = AVAssetReaderTrackOutput(track: track, outputSettings: [
        kCVPixelBufferPixelFormatTypeKey as String: format,
    ])
    output.alwaysCopiesSampleData = false
    return output
}

/// Decode the original video in display order. Core Image supplies a linear
/// Rec.2020 observation in coded orientation; when `matteOutputDir` is
/// supplied, Vision also supplies per-frame Person, Skin, Sky L8 observations
/// and face pose metadata. Neither chooses a style.
func observeLiveStyleVideo(
    inputPath: String,
    outputPath: String,
    matteOutputDir: String? = nil
) throws -> LiveStyleVideoFacts {
    func failure(_ message: String) -> NSError {
        NSError(domain: "XDRemuxAppleAdapter.LiveStyleVideo", code: 1,
                userInfo: [NSLocalizedDescriptionKey: message])
    }

    installLiveVideoCrashDiagnostics()
    liveVideoTrace("enter observeLiveStyleVideo input=\(URL(fileURLWithPath: inputPath).lastPathComponent) matteDir=\(matteOutputDir != nil)")
    let asset = AVURLAsset(url: URL(fileURLWithPath: inputPath))
    let tracks = asset.tracks(withMediaType: .video).filter(\.isEnabled)
    liveVideoTrace("loaded asset videoTracks=\(tracks.count)")
    guard tracks.count == 1, let track = tracks.first else {
        throw failure("expected exactly one enabled primary video track")
    }
    guard let space = CGColorSpace(name: CGColorSpace.extendedLinearITUR_2020) else {
        throw failure("extended linear Rec.2020 is unavailable")
    }
    let reader = try AVAssetReader(asset: asset)
    let frames = liveVideoReaderOutput(track)
    guard reader.canAdd(frames) else { throw failure("cannot attach the video decoder") }
    reader.add(frames)
    guard reader.startReading() else { throw reader.error ?? failure("video decoder did not start") }
    defer { if reader.status == .reading { reader.cancelReading() } }

    guard FileManager.default.createFile(atPath: outputPath, contents: nil) else {
        throw failure("cannot create the linear video observation")
    }
    let file = try FileHandle(forWritingTo: URL(fileURLWithPath: outputPath))
    defer { try? file.close() }

    var personFile: FileHandle?
    var skinFile: FileHandle?
    var skyFile: FileHandle?
    var personPath: String?
    var skinPath: String?
    var skyPath: String?
    if let dirPath = matteOutputDir, !dirPath.isEmpty {
        let dirURL = URL(fileURLWithPath: dirPath, isDirectory: true)
        try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
        let pURL = dirURL.appendingPathComponent("person.l8")
        let sURL = dirURL.appendingPathComponent("skin.l8")
        let kURL = dirURL.appendingPathComponent("sky.l8")
        for url in [pURL, sURL, kURL] {
            guard FileManager.default.createFile(atPath: url.path, contents: nil) else {
                throw failure("cannot create matte observation file \(url.lastPathComponent)")
            }
        }
        personPath = pURL.path
        skinPath = sURL.path
        skyPath = kURL.path
        personFile = try FileHandle(forWritingTo: pURL)
        skinFile = try FileHandle(forWritingTo: sURL)
        skyFile = try FileHandle(forWritingTo: kURL)
    }
    defer {
        try? personFile?.close()
        try? skinFile?.close()
        try? skyFile?.close()
    }

    liveVideoTrace("reader started, creating CIContext")
    let context = CIContext(options: [
        .workingColorSpace: space, .cacheIntermediates: false,
    ])
    liveVideoTrace("CIContext created; creating LiveFrameVisionObserver=\(personFile != nil)")
    let observer = personFile == nil ? nil : LiveFrameVisionObserver()
    liveVideoTrace("LiveFrameVisionObserver created")
    var stamps: [LiveStyleVideoFacts.Time] = []
    var allFaces: [[LiveStyleFaceObservation]] = []
    var visionSeconds = 0.0
    var visionRequestSeconds: [String: Double] = [:]
    var width = 0, height = 0
    var matteWidth: Int?
    var matteHeight: Int?
    var pendingVisionBuffers: [[CVPixelBuffer]] = [[], [], []]
    let visionBatchSize = 8
    func flushVisionBatch() throws {
        guard let observer, let pf = personFile, let sf = skinFile, let kf = skyFile,
              let mw = matteWidth, let mh = matteHeight, !pendingVisionBuffers[0].isEmpty else {
            return
        }
        let batchStart = ProcessInfo.processInfo.systemUptime
        let observations = try observer.observeBatch(
            buffersByLane: pendingVisionBuffers,
            matteWidth: mw,
            matteHeight: mh
        )
        visionSeconds += ProcessInfo.processInfo.systemUptime - batchStart
        for vision in observations {
            for (name, elapsed) in vision.requestSeconds {
                visionRequestSeconds[name, default: 0.0] += elapsed
            }
            try pf.write(contentsOf: vision.person)
            try sf.write(contentsOf: vision.skin)
            try kf.write(contentsOf: vision.sky)
            allFaces.append(vision.faces)
        }
        for lane in 0..<pendingVisionBuffers.count { pendingVisionBuffers[lane].removeAll(keepingCapacity: true) }
    }
    var previous = CMTime.invalid
    while let frame = frames.copyNextSampleBuffer() {
        if stamps.count < 2 { liveVideoTrace("got sampleBuffer frameIndex=\(stamps.count)") }
        try autoreleasepool {
            let time = frame.presentationTimeStamp
            guard time.isNumeric, !previous.isValid || time > previous,
                  let pixels = frame.imageBuffer else {
                throw failure("primary video has an invalid or non-increasing frame timestamp")
            }
            let image = CIImage(cvPixelBuffer: pixels)
            if stamps.isEmpty { liveVideoTrace("frame 0 CIImage created extent=\(Int(image.extent.width))x\(Int(image.extent.height))") }
            let extent = image.extent
            guard extent.width >= 2, extent.height >= 2 else { throw failure("invalid video geometry") }
            let scale = min(1, 128 / max(extent.width, extent.height))
            let targetWidth = max(2, Int((extent.width * scale / 2).rounded()) * 2)
            let targetHeight = max(2, Int((extent.height * scale / 2).rounded()) * 2)
            if stamps.isEmpty {
                width = targetWidth
                height = targetHeight
                if personFile != nil {
                    let mScale = min(1, 256 / max(extent.width, extent.height))
                    matteWidth = max(2, Int((extent.width * mScale / 2).rounded()) * 2)
                    matteHeight = max(2, Int((extent.height * mScale / 2).rounded()) * 2)
                }
            }
            guard width == targetWidth, height == targetHeight else {
                throw failure("video dimensions change within the clip")
            }
            let fitted = image.transformed(by: CGAffineTransform(translationX: -extent.minX, y: -extent.minY))
                .transformed(by: CGAffineTransform(scaleX: CGFloat(width) / extent.width,
                                                   y: CGFloat(height) / extent.height))
            let bytesPerRow = width * 4 * MemoryLayout<Float>.size
            var linear = Data(count: bytesPerRow * height)
            linear.withUnsafeMutableBytes { bytes in
                context.render(fitted, toBitmap: bytes.baseAddress!, rowBytes: bytesPerRow,
                               bounds: CGRect(x: 0, y: 0, width: width, height: height),
                               format: .RGBAf, colorSpace: space)
            }
            try file.write(contentsOf: linear)
            if stamps.isEmpty { liveVideoTrace("frame 0 CI linear render done") }

            if observer != nil, matteWidth != nil, matteHeight != nil {
                // Materialize a single image at the matte output resolution.
                // Otherwise each Vision request renders the full HDR source.
                let mw = matteWidth!, mh = matteHeight!
                let scaled = image.transformed(by: CGAffineTransform(
                    translationX: -extent.minX, y: -extent.minY
                )).transformed(by: CGAffineTransform(
                    scaleX: CGFloat(mw) / extent.width, y: CGFloat(mh) / extent.height
                ))
                let pixelBytes = mw * mh * 4
                var staged = Data(count: pixelBytes)
                staged.withUnsafeMutableBytes { dst in
                    guard let base = dst.baseAddress else { return }
                    context.render(scaled, toBitmap: base, rowBytes: mw * 4,
                                   bounds: CGRect(x: 0, y: 0, width: mw, height: mh),
                                   format: .BGRA8,
                                   colorSpace: CGColorSpace(name: CGColorSpace.sRGB))
                }
                // Vision requires IOSurface-backed CVPixelBuffers on macOS. Give each
                // concurrent lane its own independent IOSurface-backed CVPixelBuffer so
                // no CGImage texture-cache key or IOSurface is shared across lanes.
                let ioAttrs = [kCVPixelBufferIOSurfacePropertiesKey as String: [:]] as CFDictionary
                for lane in 0..<3 {
                    var allocated: CVPixelBuffer?
                    let pbStatus = CVPixelBufferCreate(
                        kCFAllocatorDefault, mw, mh, kCVPixelFormatType_32BGRA, ioAttrs, &allocated
                    )
                    guard pbStatus == kCVReturnSuccess, let input = allocated,
                          CVPixelBufferGetIOSurface(input) != nil else {
                        throw failure("cannot allocate IOSurface-backed Vision pixel buffer")
                    }
                    CVPixelBufferLockBaseAddress(input, [])
                    if let base = CVPixelBufferGetBaseAddress(input) {
                        let dstStride = CVPixelBufferGetBytesPerRow(input)
                        staged.withUnsafeBytes { src in
                            if let srcBase = src.baseAddress {
                                for row in 0..<mh {
                                    memcpy(base.advanced(by: row * dstStride),
                                           srcBase.advanced(by: row * mw * 4), mw * 4)
                                }
                            }
                        }
                    }
                    CVPixelBufferUnlockBaseAddress(input, [])
                    pendingVisionBuffers[lane].append(input)
                }
                if stamps.isEmpty { liveVideoTrace("frame 0 Vision IOSurface CVPixelBuffers rendered \(mw)x\(mh)") }
                if pendingVisionBuffers[0].count >= visionBatchSize {
                    try flushVisionBatch()
                }
            }

            stamps.append(LiveStyleVideoFacts.Time(time))
            previous = time
        }
    }
    liveVideoTrace("decode loop done frames=\(stamps.count); final flushVisionBatch")
    try flushVisionBatch()
    liveVideoTrace("observeLiveStyleVideo all Vision done")
    let end = track.timeRange.end
    guard reader.status == .completed, !stamps.isEmpty, end.isNumeric, end > previous else {
        throw reader.error ?? failure("video returned no complete presentation timeline")
    }
    let aac = asset.tracks(withMediaType: .audio).compactMap { track -> LiveStyleVideoFacts.AACFormat? in
        guard track.formatDescriptions.count == 1,
              let description = track.formatDescriptions.first else { return nil }
        guard let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(description as! CMAudioFormatDescription) else {
            return nil
        }
        let format = asbd.pointee
        guard format.mFormatID == kAudioFormatMPEG4AAC,
              format.mFramesPerPacket > 0, format.mChannelsPerFrame > 0 else { return nil }
        return LiveStyleVideoFacts.AACFormat(trackId: track.trackID, framesPerPacket: format.mFramesPerPacket,
                                            channelCount: format.mChannelsPerFrame)
    }
    return LiveStyleVideoFacts(
        trackId: track.trackID,
        width: width,
        height: height,
        frames: stamps,
        end: LiveStyleVideoFacts.Time(end),
        aac: aac,
        matteWidth: matteWidth,
        matteHeight: matteHeight,
        personMattePath: personPath,
        skinMattePath: skinPath,
        skyMattePath: skyPath,
        faces: personFile != nil ? allFaces : nil,
        visionSeconds: visionSeconds,
        visionRequestSeconds: visionRequestSeconds
    )
}

/// Apply a Rust-computed linear Rec.2020 RGBAf32 3D LUT (`dimension^3`) to the
/// primary video track and encode a BT.2100 HLG Main10 donor MOV preserving
/// exact presentation timestamps and dimensions.
func applyLiveStyleLut(
    inputPath: String,
    lutPath: String,
    outputPath: String,
    dimension: Int
) throws {
    func failure(_ message: String) -> NSError {
        NSError(domain: "XDRemuxAppleAdapter.LiveStyleLut", code: 1,
                userInfo: [NSLocalizedDescriptionKey: message])
    }
    guard (2...65).contains(dimension) else {
        throw failure("3D LUT dimension out of range")
    }
    let lutData = try Data(contentsOf: URL(fileURLWithPath: lutPath))
    let expectedBytes = dimension * dimension * dimension * 16
    guard lutData.count == expectedBytes else {
        throw failure("3D LUT byte count mismatch: got \(lutData.count), expected \(expectedBytes)")
    }
    installLiveVideoCrashDiagnostics()
    liveVideoTrace("enter applyLiveStyleLUT input=\(URL(fileURLWithPath: inputPath).lastPathComponent)")
    let asset = AVURLAsset(url: URL(fileURLWithPath: inputPath))
    let tracks = asset.tracks(withMediaType: .video).filter(\.isEnabled)
    liveVideoTrace("loaded asset videoTracks=\(tracks.count)")
    guard tracks.count == 1, let track = tracks.first else {
        throw failure("expected exactly one enabled primary video track")
    }
    guard let linear2020 = CGColorSpace(name: CGColorSpace.extendedLinearITUR_2020),
          let hlg = CGColorSpace(name: CGColorSpace.itur_2100_HLG) else {
        throw failure("Rec.2020 linear and BT.2100 HLG color spaces are required")
    }
    let natural = track.naturalSize
    let width = Int(natural.width.rounded())
    let height = Int(natural.height.rounded())
    guard width >= 2, height >= 2, width % 2 == 0, height % 2 == 0 else {
        throw failure("primary video dimensions must be positive even integers")
    }

    let reader = try AVAssetReader(asset: asset)
    let readerOutput = liveVideoReaderOutput(track)
    guard reader.canAdd(readerOutput) else { throw failure("cannot attach reader output") }
    reader.add(readerOutput)
    guard reader.startReading() else { throw reader.error ?? failure("reader did not start") }
    defer { if reader.status == .reading { reader.cancelReading() } }

    let outURL = URL(fileURLWithPath: outputPath)
    if FileManager.default.fileExists(atPath: outURL.path) {
        try FileManager.default.removeItem(at: outURL)
    }
    let writer = try AVAssetWriter(outputURL: outURL, fileType: .mov)
    writer.movieTimeScale = asset.duration.timescale > 0 ? asset.duration.timescale : 600
    let targetBps = max(4_000_000, Int(track.estimatedDataRate > 0 ? track.estimatedDataRate : 12_000_000))
    let writerInput = AVAssetWriterInput(mediaType: .video, outputSettings: [
        AVVideoCodecKey: AVVideoCodecType.hevc,
        AVVideoWidthKey: width,
        AVVideoHeightKey: height,
        AVVideoColorPropertiesKey: [
            AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_2020,
            AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_2100_HLG,
            AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_2020,
        ],
        AVVideoCompressionPropertiesKey: [
            AVVideoAverageBitRateKey: targetBps,
            AVVideoProfileLevelKey: kVTProfileLevel_HEVC_Main10_AutoLevel,
            AVVideoAllowFrameReorderingKey: false,
        ],
    ])
    writerInput.mediaTimeScale = track.naturalTimeScale
    let adaptor = AVAssetWriterInputPixelBufferAdaptor(
        assetWriterInput: writerInput,
        sourcePixelBufferAttributes: [
            kCVPixelBufferWidthKey as String: width,
            kCVPixelBufferHeightKey as String: height,
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        ]
    )
    guard writer.canAdd(writerInput) else { throw failure("cannot attach HLG writer input") }
    writer.add(writerInput)
    guard writer.startWriting() else { throw writer.error ?? failure("writer did not start") }
    defer { if writer.status == .writing { writer.cancelWriting() } }
    writer.startSession(atSourceTime: .zero)
    guard let pool = adaptor.pixelBufferPool else { throw failure("writer pixel buffer pool unavailable") }

    let context = CIContext(options: [
        .workingColorSpace: linear2020,
        .workingFormat: CIFormat.RGBAf,
        .cacheIntermediates: false,
    ])
    guard let cubeFilter = CIFilter(name: "CIColorCubeWithColorSpace") else {
        throw failure("CIColorCubeWithColorSpace filter is unavailable")
    }
    cubeFilter.setValue(dimension, forKey: "inputCubeDimension")
    cubeFilter.setValue(lutData, forKey: "inputCubeData")
    cubeFilter.setValue(hlg, forKey: "inputColorSpace")

    let canvas = CGRect(x: 0, y: 0, width: width, height: height)
    while let sample = readerOutput.copyNextSampleBuffer() {
        try autoreleasepool {
            let pts = sample.presentationTimeStamp
            guard pts.isNumeric, let srcBuffer = sample.imageBuffer else {
                throw failure("invalid sample buffer while applying LUT")
            }
            let image = CIImage(cvPixelBuffer: srcBuffer)
            cubeFilter.setValue(image, forKey: kCIInputImageKey)
            guard let styled = cubeFilter.outputImage else {
                throw failure("CIColorCubeWithColorSpace produced nil output")
            }
            var dstBuffer: CVPixelBuffer?
            let status = CVPixelBufferPoolCreatePixelBuffer(nil, pool, &dstBuffer)
            guard status == kCVReturnSuccess, let dstBuffer else {
                throw failure("CVPixelBufferPoolCreatePixelBuffer failed with \(status)")
            }
            context.render(styled, to: dstBuffer, bounds: canvas, colorSpace: hlg)
            CVBufferSetAttachment(dstBuffer, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_2020, .shouldPropagate)
            CVBufferSetAttachment(dstBuffer, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_2100_HLG, .shouldPropagate)
            CVBufferSetAttachment(dstBuffer, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020, .shouldPropagate)
            let deadline = DispatchTime.now() + .seconds(30)
            while !writerInput.isReadyForMoreMediaData {
                guard writer.status == .writing, DispatchTime.now() < deadline else {
                    throw writer.error ?? failure("writer stalled")
                }
                Thread.sleep(forTimeInterval: 0.001)
            }
            guard adaptor.append(dstBuffer, withPresentationTime: pts) else {
                throw writer.error ?? failure("writer rejected frame")
            }
        }
    }
    writer.endSession(atSourceTime: track.timeRange.end)
    writerInput.markAsFinished()
    let done = DispatchSemaphore(value: 0)
    writer.finishWriting { done.signal() }
    guard done.wait(timeout: .now() + .seconds(60)) == .success, writer.status == .completed else {
        throw writer.error ?? failure("Mode B LUT HLG encode did not complete")
    }
}
