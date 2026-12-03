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

guard CommandLine.arguments.count == 3 else {
    throw CocoaError(.fileReadCorruptFile, userInfo: [
        NSLocalizedDescriptionKey: "provide the native and portable Portrait HEIF paths"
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
let errors = zip(native.pixels, portable.pixels).map { abs($0.0 - $0.1) }
let intrinsicErrors = zip(native.intrinsic, portable.intrinsic).map { abs($0.0 - $0.1) }
let report: [String: Any] = [
    "width": native.width, "height": native.height,
    "reference_width": native.referenceWidth, "reference_height": native.referenceHeight,
    "disparity_mean_absolute_error": errors.reduce(0.0) { $0 + Double($1) } / Double(errors.count),
    "disparity_max_absolute_error": errors.max()!,
    "intrinsic_matrix_max_absolute_error": intrinsicErrors.max()!,
]
let encoded = try JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys])
print(String(decoding: encoded, as: UTF8.self))
