import AVFoundation
import CoreGraphics
import CoreImage
import Metal
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// The Rust runtime supplies the raster and owns the Styles resource and
/// publication policy. This request describes only the VideoToolbox primitive
/// needed to produce Apple's Main10 Linear Thumbnail resource.
struct VideoToolboxMain10Request: Decodable {
    let rawWidth: UInt32
    let rawHeight: UInt32
    let rawBytesPerRow: UInt32
    let rawComponentBits: UInt32
    let quality: Double
    let hvccPath: String
    let frameCount: Int?

    enum CodingKeys: String, CodingKey {
        case rawWidth = "raw_width"
        case rawHeight = "raw_height"
        case rawBytesPerRow = "raw_bytes_per_row"
        case rawComponentBits = "raw_component_bits"
        case quality
        case hvccPath = "hvcc_path"
        case frameCount = "frame_count"
    }
}

struct VideoToolboxMain10Facts: Encodable {
    let width: Int
    let height: Int
    let annexBLength: Int
    let hvccLength: Int
    let hardwareAccelerationAllowed: Bool
    let usingHardwareAcceleratedEncoder: Bool?
    let encoderID: String?
    // Observed compressed sample format, not merely requested VT properties.
    let colorPrimaries: String?
    let transferFunction: String?
    let yCbCrMatrix: String?
    let frameLengths: [Int]?

    enum CodingKeys: String, CodingKey {
        case width
        case height
        case annexBLength = "annex_b_length"
        case hvccLength = "hvcc_length"
        case hardwareAccelerationAllowed = "hardware_acceleration_allowed"
        case usingHardwareAcceleratedEncoder = "using_hardware_accelerated_encoder"
        case encoderID = "encoder_id"
        case colorPrimaries = "color_primaries"
        case transferFunction = "transfer_function"
        case yCbCrMatrix = "ycbcr_matrix"
        case frameLengths = "frame_lengths"
    }
}

private final class Main10EncoderState {
    var annexB = Data()
    var frameLengths: [Int] = []
    var hvcc = Data()
    var wroteParameterSets = false
    var error: String?
    var colorPrimaries: String?
    var transferFunction: String?
    var yCbCrMatrix: String?
}

private func main10Error(_ message: String, status: OSStatus = -1) -> NSError {
    NSError(
        domain: "XDRemuxAppleAdapter.VideoToolbox",
        code: Int(status),
        userInfo: [NSLocalizedDescriptionKey: message]
    )
}

private func checkMain10Status(_ status: OSStatus, _ message: String) throws {
    guard status == noErr else {
        throw main10Error("\(message): OSStatus \(status)", status: status)
    }
}

private func copyMain10SessionProperty(
    _ session: VTCompressionSession,
    key: CFString
) -> CFTypeRef? {
    var value: CFTypeRef?
    let status = withUnsafeMutablePointer(to: &value) { valueOut in
        VTSessionCopyProperty(
            session,
            key: key,
            allocator: kCFAllocatorDefault,
            valueOut: valueOut
        )
    }
    return status == noErr ? value : nil
}

private func main10HardwareEncoderUsed(_ session: VTCompressionSession) -> Bool? {
    guard let value = copyMain10SessionProperty(
        session,
        key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder
    ) else {
        return nil
    }
    return (value as? NSNumber)?.boolValue
}

private func main10EncoderID(_ session: VTCompressionSession) -> String? {
    copyMain10SessionProperty(
        session,
        key: kVTCompressionPropertyKey_EncoderID
    ) as? String
}

private func appendMain10StartCode(_ data: inout Data) {
    data.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
}

private func appendMain10ParameterSets(
    from formatDescription: CMFormatDescription,
    to data: inout Data
) throws -> Int32 {
    var parameterSetCount = 0
    var nalUnitHeaderLength: Int32 = 0
    var firstPointer: UnsafePointer<UInt8>?
    var firstSize = 0
    let firstStatus = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        formatDescription,
        parameterSetIndex: 0,
        parameterSetPointerOut: &firstPointer,
        parameterSetSizeOut: &firstSize,
        parameterSetCountOut: &parameterSetCount,
        nalUnitHeaderLengthOut: &nalUnitHeaderLength
    )
    try checkMain10Status(firstStatus, "could not read HEVC parameter sets")
    if let pointer = firstPointer, firstSize > 0 {
        appendMain10StartCode(&data)
        data.append(pointer, count: firstSize)
    }
    if parameterSetCount > 1 {
        for index in 1..<parameterSetCount {
            var pointer: UnsafePointer<UInt8>?
            var size = 0
            var count = 0
            var headerLength: Int32 = 0
            let status = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                formatDescription,
                parameterSetIndex: index,
                parameterSetPointerOut: &pointer,
                parameterSetSizeOut: &size,
                parameterSetCountOut: &count,
                nalUnitHeaderLengthOut: &headerLength
            )
            try checkMain10Status(status, "could not read HEVC parameter set \(index)")
            if let pointer, size > 0 {
                appendMain10StartCode(&data)
                data.append(pointer, count: size)
            }
        }
    }
    return nalUnitHeaderLength
}

private func appendMain10SampleData(
    _ sampleBuffer: CMSampleBuffer,
    nalUnitHeaderLength: Int32,
    to data: inout Data
) throws {
    guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else {
        throw main10Error("compressed sample has no block buffer")
    }
    var totalLength = 0
    var dataPointer: UnsafeMutablePointer<Int8>?
    let status = CMBlockBufferGetDataPointer(
        blockBuffer,
        atOffset: 0,
        lengthAtOffsetOut: nil,
        totalLengthOut: &totalLength,
        dataPointerOut: &dataPointer
    )
    try checkMain10Status(status, "could not access compressed sample data")
    guard let dataPointer else {
        throw main10Error("compressed sample data pointer is nil")
    }
    let bytes = UnsafeRawPointer(dataPointer).assumingMemoryBound(to: UInt8.self)
    let headerLength = Int(nalUnitHeaderLength)
    guard (1...4).contains(headerLength) else {
        throw main10Error("VideoToolbox returned an invalid NAL header length")
    }
    var offset = 0
    while offset + headerLength <= totalLength {
        var nalLength = 0
        for index in 0..<headerLength {
            nalLength = (nalLength << 8) | Int(bytes[offset + index])
        }
        offset += headerLength
        guard nalLength > 0, offset + nalLength <= totalLength else {
            throw main10Error("compressed sample contains an invalid NAL length")
        }
        appendMain10StartCode(&data)
        data.append(bytes + offset, count: nalLength)
        offset += nalLength
    }
    guard offset == totalLength else {
        throw main10Error("compressed sample contains a truncated NAL header")
    }
}

private let main10CompressionCallback: VTCompressionOutputCallback = {
    refcon, _, status, _, sampleBuffer in
    guard let refcon else { return }
    let state = Unmanaged<Main10EncoderState>
        .fromOpaque(refcon)
        .takeUnretainedValue()
    guard status == noErr else {
        state.error = "VideoToolbox callback status \(status)"
        return
    }
    guard let sampleBuffer,
          CMSampleBufferDataIsReady(sampleBuffer),
          let formatDescription = CMSampleBufferGetFormatDescription(sampleBuffer) else {
        state.error = "VideoToolbox callback returned an incomplete sample"
        return
    }
    // Capture the effective color information on the actual compressed sample.
    // VTSessionSetProperty may be ignored or rejected by a hardware encoder.
    if let extensions = CMFormatDescriptionGetExtensions(formatDescription) as? [String: Any] {
        state.colorPrimaries = extensions[kCMFormatDescriptionExtension_ColorPrimaries as String] as? String
        state.transferFunction = extensions[kCMFormatDescriptionExtension_TransferFunction as String] as? String
        state.yCbCrMatrix = extensions[kCMFormatDescriptionExtension_YCbCrMatrix as String] as? String
    }
    if state.hvcc.isEmpty,
       let extensions = CMFormatDescriptionGetExtensions(formatDescription) as? [String: Any],
       let atoms = extensions[kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms as String]
            as? [String: Any],
       let hvcc = atoms["hvcC"] as? Data {
        state.hvcc = hvcc
    }
    do {
        let start = state.annexB.count
        let nalUnitHeaderLength: Int32
        if !state.wroteParameterSets {
            nalUnitHeaderLength = try appendMain10ParameterSets(
                from: formatDescription,
                to: &state.annexB
            )
            state.wroteParameterSets = true
        } else {
            var pointer: UnsafePointer<UInt8>?
            var size = 0
            var count = 0
            var headerLength: Int32 = 0
            let parameterStatus = CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                formatDescription,
                parameterSetIndex: 0,
                parameterSetPointerOut: &pointer,
                parameterSetSizeOut: &size,
                parameterSetCountOut: &count,
                nalUnitHeaderLengthOut: &headerLength
            )
            try checkMain10Status(
                parameterStatus,
                "could not read VideoToolbox NAL header length"
            )
            nalUnitHeaderLength = headerLength
        }
        try appendMain10SampleData(
            sampleBuffer,
            nalUnitHeaderLength: nalUnitHeaderLength,
            to: &state.annexB
        )
        state.frameLengths.append(state.annexB.count - start)
    } catch {
        state.error = error.localizedDescription
    }
}

private func attachMain10ColorTags(_ buffer: CVPixelBuffer, videoLog: Bool) {
    let tags: [(CFString, CFString)] = [
        (kCVImageBufferColorPrimariesKey, videoLog ? kCVImageBufferColorPrimaries_ITU_R_2020 : kCVImageBufferColorPrimaries_ITU_R_709_2),
        (kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2),
        (kCVImageBufferYCbCrMatrixKey, videoLog ? kCVImageBufferYCbCrMatrix_ITU_R_2020 : kCVImageBufferYCbCrMatrix_ITU_R_601_4),
    ]
    for (key, value) in tags {
        CVBufferSetAttachment(buffer, key, value, .shouldPropagate)
    }
}

/// Copy 16-bit little-endian RGB Apple Log codes into a 16-bit RGBA buffer,
/// then let VideoToolbox move those codes into 10-bit biplanar video-range
/// YUV. The color tags stay the existing 709 / 709 / 601 identification.
/// This is not an sRGB, PQ, HLG, or linear retag, and it does not quantize
/// the codes to 8-bit before the Main10 encode.
private func makeMain10PixelBuffer(
    data: Data,
    width: Int,
    height: Int,
    bytesPerRow: Int,
    videoLog: Bool
) throws -> CVPixelBuffer {
    guard width > 0, height > 0, width % 2 == 0, height % 2 == 0 else {
        throw main10Error("raw RGB16 raster geometry must be non-zero and even")
    }
    let expectedBytes = bytesPerRow.multipliedReportingOverflow(by: height)
    guard !expectedBytes.overflow, data.count == expectedBytes.partialValue else {
        throw main10Error("raw RGB16 raster length does not match its geometry")
    }
    guard bytesPerRow >= width * 6 else {
        throw main10Error("raw RGB16 raster row is shorter than width * 6")
    }

    let sourceAttributes: CFDictionary = [
        kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_64RGBALE,
        kCVPixelBufferWidthKey: width,
        kCVPixelBufferHeightKey: height,
        kCVPixelBufferIOSurfacePropertiesKey: [:],
    ] as CFDictionary
    var sourceBuffer: CVPixelBuffer?
    try checkMain10Status(
        CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_64RGBALE,
            sourceAttributes,
            &sourceBuffer
        ),
        "CVPixelBufferCreate failed for 16-bit RGB"
    )
    guard let sourceBuffer else {
        throw main10Error("CVPixelBufferCreate returned nil")
    }
    try checkMain10Status(
        CVPixelBufferLockBaseAddress(sourceBuffer, []),
        "CVPixelBufferLockBaseAddress failed"
    )
    var sourceLocked = true
    defer {
        if sourceLocked {
            CVPixelBufferUnlockBaseAddress(sourceBuffer, [])
        }
    }
    guard let baseAddress = CVPixelBufferGetBaseAddress(sourceBuffer) else {
        throw main10Error("VideoToolbox pixel buffer has no base address")
    }
    let destination = baseAddress.assumingMemoryBound(to: UInt16.self)
    let destinationBytesPerRow = CVPixelBufferGetBytesPerRow(sourceBuffer)
    guard destinationBytesPerRow >= width * 8, destinationBytesPerRow % 2 == 0 else {
        throw main10Error("16-bit RGBA pixel buffer row is shorter than width * 8")
    }
    data.withUnsafeBytes { rawBuffer in
        let source = rawBuffer.baseAddress!.assumingMemoryBound(to: UInt8.self)
        for y in 0..<height {
            let sourceRow = source.advanced(by: y * bytesPerRow)
            let destinationRow = destination.advanced(by: y * destinationBytesPerRow / 2)
            for x in 0..<width {
                let sourcePixel = sourceRow.advanced(by: x * 6)
                let destinationPixel = destinationRow.advanced(by: x * 4)
                destinationPixel[0] = UInt16(sourcePixel[0]) | (UInt16(sourcePixel[1]) << 8)
                destinationPixel[1] = UInt16(sourcePixel[2]) | (UInt16(sourcePixel[3]) << 8)
                destinationPixel[2] = UInt16(sourcePixel[4]) | (UInt16(sourcePixel[5]) << 8)
                destinationPixel[3] = 0xffff
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(sourceBuffer, [])
    sourceLocked = false
    attachMain10ColorTags(sourceBuffer, videoLog: videoLog)

    let encodedAttributes: CFDictionary = [
        kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
        kCVPixelBufferWidthKey: width,
        kCVPixelBufferHeightKey: height,
        kCVPixelBufferIOSurfacePropertiesKey: [:],
    ] as CFDictionary
    var encodedBuffer: CVPixelBuffer?
    try checkMain10Status(
        CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            encodedAttributes,
            &encodedBuffer
        ),
        "CVPixelBufferCreate failed for 10-bit video-range YUV"
    )
    guard let encodedBuffer else {
        throw main10Error("CVPixelBufferCreate returned nil")
    }
    attachMain10ColorTags(encodedBuffer, videoLog: videoLog)
    var transfer: VTPixelTransferSession?
    try checkMain10Status(
        VTPixelTransferSessionCreate(
            allocator: kCFAllocatorDefault,
            pixelTransferSessionOut: &transfer
        ),
        "VTPixelTransferSessionCreate failed"
    )
    guard let transfer else {
        throw main10Error("VTPixelTransferSessionCreate returned nil")
    }
    try checkMain10Status(
        VTPixelTransferSessionTransferImage(transfer, from: sourceBuffer, to: encodedBuffer),
        "VTPixelTransferSessionTransferImage failed"
    )
    return encodedBuffer
}

/// Run exactly the non-tiled VideoToolbox Main10 primitive used by the
/// historical Styles path. No Styles policy or container assembly lives here.
func encodeVideoToolboxMain10(
    inputPath: String,
    outputPath: String,
    configuration: VideoToolboxMain10Request
) throws -> VideoToolboxMain10Facts {
    guard configuration.rawWidth > 0, configuration.rawHeight > 0 else {
        throw main10Error("raw RGB16 raster geometry must be non-zero")
    }
    guard configuration.rawComponentBits == 16 else {
        throw main10Error("VideoToolbox input must be 16-bit Apple Log RGB codes")
    }
    guard configuration.quality.isFinite, (0.0...1.0).contains(configuration.quality) else {
        throw main10Error("VideoToolbox quality must be finite and within 0 through 1")
    }
    guard !configuration.hvccPath.isEmpty else {
        throw main10Error("VideoToolbox hvcC output path is empty")
    }
    let width = Int(configuration.rawWidth)
    let height = Int(configuration.rawHeight)
    let bytesPerRow = Int(configuration.rawBytesPerRow)
    guard width <= Int.max / 8, height <= Int.max / max(bytesPerRow, 1) else {
        throw main10Error("raw RGB16 raster geometry overflows")
    }
    let data = try Data(contentsOf: URL(fileURLWithPath: inputPath), options: [.mappedIfSafe])
    let count = configuration.frameCount ?? 1
    let videoLog = configuration.frameCount != nil
    let frameSize = bytesPerRow * height
    guard count > 0, frameSize > 0, count <= Int.max / frameSize, data.count == frameSize * count else {
        throw main10Error("RGB16 sequence length does not match its frame layout")
    }
    let state = Main10EncoderState()
    let encoderSpecification: CFDictionary = [
        kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true,
    ] as CFDictionary
    let imageBufferAttributes: CFDictionary = [
        kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
        kCVPixelBufferWidthKey: width,
        kCVPixelBufferHeightKey: height,
        kCVPixelBufferIOSurfacePropertiesKey: [:],
    ] as CFDictionary

    var session: VTCompressionSession?
    try checkMain10Status(
        VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: encoderSpecification,
            imageBufferAttributes: imageBufferAttributes,
            compressedDataAllocator: nil,
            outputCallback: main10CompressionCallback,
            refcon: Unmanaged.passUnretained(state).toOpaque(),
            compressionSessionOut: &session
        ),
        "VTCompressionSessionCreate failed"
    )
    guard let session else {
        throw main10Error("VTCompressionSessionCreate returned nil")
    }
    defer { VTCompressionSessionInvalidate(session) }

    try checkMain10Status(
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_ProfileLevel,
            value: kVTProfileLevel_HEVC_Main10_AutoLevel
        ),
        "setting HEVC Main10 profile failed"
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_AllowFrameReordering,
        value: kCFBooleanFalse
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
        value: 1 as CFTypeRef
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
        value: 1 as CFTypeRef
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_RealTime,
        value: kCFBooleanFalse
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_Quality,
        value: configuration.quality as CFTypeRef
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_ColorPrimaries,
        value: videoLog ? kCVImageBufferColorPrimaries_ITU_R_2020 : kCVImageBufferColorPrimaries_ITU_R_709_2
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_TransferFunction,
        value: kCVImageBufferTransferFunction_ITU_R_709_2
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_YCbCrMatrix,
        value: videoLog ? kCVImageBufferYCbCrMatrix_ITU_R_2020 : kCVImageBufferYCbCrMatrix_ITU_R_601_4
    )

    try checkMain10Status(
        VTCompressionSessionPrepareToEncodeFrames(session),
        "VTCompressionSessionPrepareToEncodeFrames failed"
    )
    let frameProperties: CFDictionary = [
        kVTEncodeFrameOptionKey_ForceKeyFrame: true,
    ] as CFDictionary
    // These timestamps only order independent compressed samples. Rust binds
    // them to the original presentation timeline when it builds the MOV.
    for index in 0..<count {
        try autoreleasepool {
            let start = index * frameSize
            let pixelBuffer = try makeMain10PixelBuffer(
                data: data.subdata(in: start..<(start + frameSize)), width: width, height: height,
                bytesPerRow: bytesPerRow, videoLog: videoLog
            )
            try checkMain10Status(
                VTCompressionSessionEncodeFrame(
                    session, imageBuffer: pixelBuffer,
                    presentationTimeStamp: CMTime(value: Int64(index), timescale: videoLog ? 30 : 1),
                    duration: CMTime(value: 1, timescale: videoLog ? 30 : 1),
                    frameProperties: frameProperties, sourceFrameRefcon: nil, infoFlagsOut: nil
                ),
                "VTCompressionSessionEncodeFrame failed"
            )
        }
    }
    try checkMain10Status(
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid),
        "VTCompressionSessionCompleteFrames failed"
    )
    if let error = state.error {
        throw main10Error(error)
    }
    guard !state.annexB.isEmpty, state.frameLengths.count == count else {
        throw main10Error("VideoToolbox did not encode every requested frame")
    }
    guard !state.hvcc.isEmpty else {
        throw main10Error("VideoToolbox format description did not expose an hvcC atom")
    }
    let usingHardwareAcceleratedEncoder = main10HardwareEncoderUsed(session)
    let encoderID = main10EncoderID(session)
    try state.annexB.write(to: URL(fileURLWithPath: outputPath), options: [.atomic])
    try state.hvcc.write(to: URL(fileURLWithPath: configuration.hvccPath), options: [.atomic])
    return VideoToolboxMain10Facts(
        width: width,
        height: height,
        annexBLength: state.annexB.count,
        hvccLength: state.hvcc.count,
        hardwareAccelerationAllowed: true,
        usingHardwareAcceleratedEncoder: usingHardwareAcceleratedEncoder,
        encoderID: encoderID,
        colorPrimaries: state.colorPrimaries,
        transferFunction: state.transferFunction,
        yCbCrMatrix: state.yCbCrMatrix,
        frameLengths: videoLog ? state.frameLengths : nil
    )
}

/// Encode concatenated 8-bit full-range L8 semantic matte planes into
/// independent 8-bit HEVC 4:2:0 IDR frames (neutral chroma 128) via VideoToolbox.
func encodeVideoToolboxL8(
    inputPath: String,
    outputPath: String,
    configuration: VideoToolboxMain10Request
) throws -> VideoToolboxMain10Facts {
    let width = Int(configuration.rawWidth)
    let height = Int(configuration.rawHeight)
    let count = configuration.frameCount ?? 1
    guard width > 0, height > 0, width % 2 == 0, height % 2 == 0, count > 0 else {
        throw main10Error("L8 matte encode requires positive even dimensions and frame count")
    }
    let frameSize = width * height
    let data = try Data(contentsOf: URL(fileURLWithPath: inputPath))
    guard data.count == frameSize * count else {
        throw main10Error("L8 matte raster length does not match width * height * frameCount")
    }

    let state = Main10EncoderState()
    let encoderSpecification: CFDictionary = [
        kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true,
    ] as CFDictionary
    let imageBufferAttributes: CFDictionary = [
        kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        kCVPixelBufferWidthKey: width,
        kCVPixelBufferHeightKey: height,
        kCVPixelBufferIOSurfacePropertiesKey: [:],
    ] as CFDictionary

    var sessionOut: VTCompressionSession?
    try checkMain10Status(
        VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: encoderSpecification,
            imageBufferAttributes: imageBufferAttributes,
            compressedDataAllocator: nil,
            outputCallback: main10CompressionCallback,
            refcon: Unmanaged.passUnretained(state).toOpaque(),
            compressionSessionOut: &sessionOut
        ),
        "VTCompressionSessionCreate failed for L8 matte"
    )
    guard let session = sessionOut else {
        throw main10Error("VTCompressionSessionCreate returned nil for L8 matte")
    }
    defer { VTCompressionSessionInvalidate(session) }

    try checkMain10Status(
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_ProfileLevel,
            value: kVTProfileLevel_HEVC_Main_AutoLevel
        ),
        "could not select HEVC Main profile for L8 matte"
    )
    try checkMain10Status(
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_Quality,
            value: NSNumber(value: configuration.quality)
        ),
        "could not set VideoToolbox quality for L8 matte"
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_AllowFrameReordering,
        value: kCFBooleanFalse
    )
    _ = VTSessionSetProperty(
        session,
        key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
        value: NSNumber(value: 1)
    )
    try checkMain10Status(
        VTCompressionSessionPrepareToEncodeFrames(session),
        "VTCompressionSessionPrepareToEncodeFrames failed for L8 matte"
    )

    let frameProperties: CFDictionary = [
        kVTEncodeFrameOptionKey_ForceKeyFrame: true,
    ] as CFDictionary
    let pixelAttrs: CFDictionary = [
        kCVPixelBufferIOSurfacePropertiesKey: [:],
    ] as CFDictionary
    for index in 0..<count {
        try autoreleasepool {
            var pbOut: CVPixelBuffer?
            try checkMain10Status(
                CVPixelBufferCreate(
                    kCFAllocatorDefault,
                    width,
                    height,
                    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    pixelAttrs,
                    &pbOut
                ),
                "CVPixelBufferCreate failed for L8 matte"
            )
            guard let pixelBuffer = pbOut else {
                throw main10Error("CVPixelBufferCreate returned nil for L8 matte")
            }
            try checkMain10Status(
                CVPixelBufferLockBaseAddress(pixelBuffer, []),
                "CVPixelBufferLockBaseAddress failed for L8 matte"
            )
            defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, []) }
            guard let yBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0),
                  let uvBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 1) else {
                throw main10Error("L8 matte pixel buffer planes unavailable")
            }
            let yStride = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0)
            let uvStride = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 1)
            let uvHeight = CVPixelBufferGetHeightOfPlane(pixelBuffer, 1)
            let yDst = yBase.assumingMemoryBound(to: UInt8.self)
            data.withUnsafeBytes { raw in
                let srcBase = raw.baseAddress!.assumingMemoryBound(to: UInt8.self).advanced(by: index * frameSize)
                for y in 0..<height {
                    yDst.advanced(by: y * yStride).update(from: srcBase.advanced(by: y * width), count: width)
                }
            }
            memset(uvBase, 128, uvStride * uvHeight)
            try checkMain10Status(
                VTCompressionSessionEncodeFrame(
                    session,
                    imageBuffer: pixelBuffer,
                    presentationTimeStamp: CMTime(value: Int64(index), timescale: 30),
                    duration: CMTime(value: 1, timescale: 30),
                    frameProperties: frameProperties,
                    sourceFrameRefcon: nil,
                    infoFlagsOut: nil
                ),
                "VTCompressionSessionEncodeFrame failed for L8 matte"
            )
        }
    }
    try checkMain10Status(
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid),
        "VTCompressionSessionCompleteFrames failed for L8 matte"
    )
    if let error = state.error {
        throw main10Error(error)
    }
    guard !state.annexB.isEmpty, state.frameLengths.count == count, !state.hvcc.isEmpty else {
        throw main10Error("VideoToolbox L8 matte encode returned incomplete samples or missing hvcC")
    }
    try state.annexB.write(to: URL(fileURLWithPath: outputPath), options: [.atomic])
    try state.hvcc.write(to: URL(fileURLWithPath: configuration.hvccPath), options: [.atomic])
    return VideoToolboxMain10Facts(
        width: width,
        height: height,
        annexBLength: state.annexB.count,
        hvccLength: state.hvcc.count,
        hardwareAccelerationAllowed: true,
        usingHardwareAcceleratedEncoder: main10HardwareEncoderUsed(session),
        encoderID: main10EncoderID(session),
        colorPrimaries: state.colorPrimaries,
        transferFunction: state.transferFunction,
        yCbCrMatrix: state.yCbCrMatrix,
        frameLengths: state.frameLengths
    )
}

private struct LivePhotoHLGManifest: Decodable {
    let width: Int
    let height: Int
    let movieTimescale: Int32
    let mediaTimescale: Int32
    let presentationTicks: [Int64]
    let movieDuration: Int64
    let targetBps: Int

    enum CodingKeys: String, CodingKey {
        case width, height
        case movieTimescale = "movie_timescale"
        case mediaTimescale = "media_timescale"
        case presentationTicks = "presentation_ticks"
        case movieDuration = "movie_duration"
        case targetBps = "target_bps"
    }
}

/// The input movie is an encoder donor. The Rust writer owns the final
/// track headers, display aperture, and all companion media.
func encodeLivePhotoHLG(manifestPath: String, outputPath: String) throws {
    let manifestURL = URL(fileURLWithPath: manifestPath)
    let manifest = try JSONDecoder().decode(LivePhotoHLGManifest.self, from: Data(contentsOf: manifestURL))
    let width = manifest.width
    let height = manifest.height
    let stamps = manifest.presentationTicks
    guard (2...8192).contains(width), (2...8192).contains(height),
          width % 2 == 0, height % 2 == 0, manifest.movieTimescale > 0, manifest.mediaTimescale > 0,
          manifest.targetBps > 0, let first = stamps.first, first == 0,
          zip(stamps, stamps.dropFirst()).allSatisfy({ $0 < $1 }) else {
        throw main10Error("invalid Live Photo HLG encode geometry or timestamps")
    }
    let end = CMTime(value: manifest.movieDuration, timescale: manifest.movieTimescale)
    guard let last = stamps.last, end > CMTime(value: last, timescale: manifest.mediaTimescale) else {
        throw main10Error("primary presentation duration does not contain the last frame")
    }
    guard let device = MTLCreateSystemDefaultDevice(),
          let linear = CGColorSpace(name: CGColorSpace.extendedLinearDisplayP3),
          let hlg = CGColorSpace(name: CGColorSpace.itur_2100_HLG) else {
        throw main10Error("Metal and the BT.2100 HLG color space are required")
    }
    let context = CIContext(mtlDevice: device, options: [
        .workingColorSpace: linear, .workingFormat: CIFormat.RGBAf, .cacheIntermediates: false,
    ])
    let output = URL(fileURLWithPath: outputPath)
    let writer = try AVAssetWriter(outputURL: output, fileType: .mov)
    writer.movieTimeScale = manifest.movieTimescale
    // Camera Live Photos are 30-60 fps, and the encoder needs a plausible
    // source cadence before it will place B-frames instead of coding every
    // sample as an IDR or a P frame.
    let durationSec = max(CMTimeGetSeconds(end), 0.1)
    let expectedFps = max(15, min(60, Int((Double(stamps.count) / durationSec).rounded())))
    let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
        AVVideoCodecKey: AVVideoCodecType.hevc,
        AVVideoWidthKey: width, AVVideoHeightKey: height,
        AVVideoColorPropertiesKey: [
            AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_2020,
            AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_2100_HLG,
            AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_2020,
        ],
        AVVideoCompressionPropertiesKey: [
            AVVideoAverageBitRateKey: manifest.targetBps,
            AVVideoProfileLevelKey: kVTProfileLevel_HEVC_Main10_AutoLevel,
            AVVideoAllowFrameReorderingKey: true,
            AVVideoExpectedSourceFrameRateKey: expectedFps,
        ],
    ])
    input.mediaTimeScale = manifest.mediaTimescale
    let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: [
        kCVPixelBufferWidthKey as String: width,
        kCVPixelBufferHeightKey as String: height,
        kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
        kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        kCVPixelBufferMetalCompatibilityKey as String: true,
    ])
    guard writer.canAdd(input) else { throw main10Error("cannot attach the HLG Main 10 writer input") }
    writer.add(input)
    guard writer.startWriting() else { throw writer.error ?? main10Error("HLG encoder did not start") }
    defer { if writer.status == .writing { writer.cancelWriting() } }
    writer.startSession(atSourceTime: .zero)
    guard let pool = adaptor.pixelBufferPool else { throw main10Error("HLG encoder has no video buffer pool") }
    let canvas = CGRect(x: 0, y: 0, width: width, height: height)
    for (index, tick) in stamps.enumerated() {
        try autoreleasepool {
            let file = manifestURL.deletingLastPathComponent().appendingPathComponent("hdr-\(index).f16")
            let data = try Data(contentsOf: file, options: .mappedIfSafe)
            guard data.count == width * height * 8 else { throw main10Error("incomplete linear HDR frame \(index)") }
            let image = CIImage(bitmapData: data, bytesPerRow: width * 8, size: canvas.size,
                                format: .RGBAh, colorSpace: linear)
            var pixelBuffer: CVPixelBuffer?
            try checkMain10Status(CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pixelBuffer),
                                  "cannot allocate Main 10 frame")
            guard let pixelBuffer else { throw main10Error("empty Main 10 pixel buffer") }
            // ColorSync's HLG profile maps linear Display P3 white to 75%
            // signal and the 1000-nit mastering peak to nominal signal white.
            context.render(image, to: pixelBuffer, bounds: canvas, colorSpace: hlg)
            CVBufferSetAttachment(pixelBuffer, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_2020, .shouldPropagate)
            CVBufferSetAttachment(pixelBuffer, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_2100_HLG, .shouldPropagate)
            CVBufferSetAttachment(pixelBuffer, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020, .shouldPropagate)
            let deadline = DispatchTime.now() + .seconds(30)
            while !input.isReadyForMoreMediaData {
                guard writer.status == .writing, DispatchTime.now() < deadline else {
                    throw writer.error ?? main10Error("HLG writer stalled")
                }
                Thread.sleep(forTimeInterval: 0.001)
            }
            guard adaptor.append(pixelBuffer, withPresentationTime: CMTime(value: tick, timescale: manifest.mediaTimescale)) else {
                throw writer.error ?? main10Error("HLG encoder rejected frame \(index)")
            }
        }
    }
    writer.endSession(atSourceTime: end)
    input.markAsFinished()
    let completion = DispatchSemaphore(value: 0)
    writer.finishWriting { completion.signal() }
    guard completion.wait(timeout: .now() + .seconds(60)) == .success, writer.status == .completed else {
        throw writer.error ?? main10Error("HLG encoding did not finish")
    }
}
