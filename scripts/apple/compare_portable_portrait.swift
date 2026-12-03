import AVFoundation
import CoreVideo
import Foundation
import ImageIO

struct DepthReadback {
    let width: Int
    let height: Int
    let pixels: [Float]
    let intrinsic: [Float]
    let referenceWidth: Double
    let referenceHeight: Double
}

func disparity(at path: String) throws -> DepthReadback {
    let url = URL(fileURLWithPath: path)
    guard let image = CGImageSourceCreateWithURL(url as CFURL, nil),
          let auxiliary = CGImageSourceCopyAuxiliaryDataInfoAtIndex(
              image, 0, kCGImageAuxiliaryDataTypeDisparity
          ) as? [AnyHashable: Any] else {
        throw CocoaError(.fileReadCorruptFile, userInfo: [NSFilePathErrorKey: path])
    }
    let depth = try AVDepthData(fromDictionaryRepresentation: auxiliary)
    guard let calibration = depth.cameraCalibrationData else {
        throw CocoaError(.fileReadCorruptFile, userInfo: [
            NSLocalizedDescriptionKey: "no camera calibration in \(path)"
        ])
    }
    let samples = depth.converting(toDepthDataType: kCVPixelFormatType_DisparityFloat16).depthDataMap
    let width = CVPixelBufferGetWidth(samples)
    let height = CVPixelBufferGetHeight(samples)
    let locked = CVPixelBufferLockBaseAddress(samples, .readOnly)
    guard locked == kCVReturnSuccess else {
        throw CocoaError(.fileReadUnknown)
    }
    defer { CVPixelBufferUnlockBaseAddress(samples, .readOnly) }
    guard width > 0, height > 0, let start = CVPixelBufferGetBaseAddress(samples) else {
        throw CocoaError(.fileReadCorruptFile)
    }
    let stride = CVPixelBufferGetBytesPerRow(samples)
    var pixels: [Float] = []
    pixels.reserveCapacity(width * height)
    for row in 0..<height {
        let data = start.advanced(by: row * stride).assumingMemoryBound(to: UInt16.self)
        for column in 0..<width {
            pixels.append(Float(Float16(bitPattern: data[column])))
        }
    }
    guard pixels.allSatisfy(\.isFinite) else { throw CocoaError(.fileReadCorruptFile) }
    let matrix = calibration.intrinsicMatrix
    let intrinsic = [matrix.columns.0, matrix.columns.1, matrix.columns.2].flatMap {
        [$0.x, $0.y, $0.z]
    }
    return DepthReadback(
        width: width, height: height, pixels: pixels, intrinsic: intrinsic,
        referenceWidth: Double(calibration.intrinsicMatrixReferenceDimensions.width),
        referenceHeight: Double(calibration.intrinsicMatrixReferenceDimensions.height)
    )
}

guard CommandLine.arguments.count == 4 else {
    throw CocoaError(.fileReadCorruptFile, userInfo: [
        NSLocalizedDescriptionKey: "provide both Portrait HEIF paths and their producer's Float16 disparity"
    ])
}
let native = try disparity(at: CommandLine.arguments[1])
let portable = try disparity(at: CommandLine.arguments[2])
guard native.width == portable.width, native.height == portable.height,
      native.referenceWidth == portable.referenceWidth,
      native.referenceHeight == portable.referenceHeight else {
    throw CocoaError(.fileReadCorruptFile, userInfo: [
        NSLocalizedDescriptionKey: "native and portable Portrait coordinate grids differ"
    ])
}
let raw = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[3]))
guard raw.count == native.pixels.count * 2 else {
    throw CocoaError(.fileReadCorruptFile, userInfo: [
        NSLocalizedDescriptionKey: "producer disparity differs from the Apple readback grid"
    ])
}
let recorded = raw.withUnsafeBytes { bytes in
    (0..<native.pixels.count).map { index in
        let bits = UInt16(littleEndian: bytes.loadUnaligned(fromByteOffset: index * 2, as: UInt16.self))
        return Float(Float16(bitPattern: bits))
    }
}
guard recorded.allSatisfy(\.isFinite) else { throw CocoaError(.fileReadCorruptFile) }

func errorStats(_ left: [Float], _ right: [Float]) -> [String: Double] {
    let errors = zip(left, right).map { abs($0.0 - $0.1) }.sorted()
    return [
        "mean_absolute_error": errors.reduce(0.0) { $0 + Double($1) } / Double(errors.count),
        "p99_absolute_error": Double(errors[Int(Double(errors.count - 1) * 0.99)]),
        "max_absolute_error": Double(errors.last!),
    ]
}

let intrinsicErrors = zip(native.intrinsic, portable.intrinsic).map { abs($0.0 - $0.1) }
let report: [String: Any] = [
    "width": native.width, "height": native.height,
    "reference_width": native.referenceWidth, "reference_height": native.referenceHeight,
    "portable_vs_native_disparity": errorStats(portable.pixels, native.pixels),
    "native_vs_recorded_disparity": errorStats(native.pixels, recorded),
    "portable_vs_recorded_disparity": errorStats(portable.pixels, recorded),
    "intrinsic_matrix_max_absolute_error": intrinsicErrors.max()!,
]
let encoded = try JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys])
print(String(decoding: encoded, as: UTF8.self))
