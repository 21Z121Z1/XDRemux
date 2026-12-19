import AVFoundation
import CoreGraphics
import CoreML
import CoreVideo
import CryptoKit
import Foundation
import Metal

struct DepthPro2CameraRequest: Decodable {
    let sampleCount: UInt32?

    enum CodingKeys: String, CodingKey {
        case sampleCount = "sample_count"
    }
}


/// Observations only. FOV is for the model crop. It is not a 35 mm
/// camera estimate and carries no fabricated confidence interval.
struct DepthPro2CameraEstimateFacts: Encodable {
    struct Sample: Encodable {
        let timeValue: Int64
        let timescale: Int32
        let imageSize: [Int]
        let cropSize: [Int]
        let horizontalDegrees: Double
        let verticalDegrees: Double

        enum CodingKeys: String, CodingKey {
            case timeValue = "time_value"
            case timescale
            case imageSize = "image_size"
            case cropSize = "crop_size"
            case horizontalDegrees = "horizontal_degrees"
            case verticalDegrees = "vertical_degrees"
        }
    }

    let weightsSHA256: String
    let samples: [Sample]

    enum CodingKeys: String, CodingKey {
        case weightsSHA256 = "weights_sha256"
        case samples
    }
}

private enum DepthPro2Error: Error, CustomStringConvertible {
    case licenseNotAccepted(String)
    case modelMissing(String)
    case invalidInput(String)
    case metalUnavailable(String)
    case inferenceFailed(String)

    var description: String {
        switch self {
        case let .licenseNotAccepted(path):
            return "Depth Pro 2 requires explicit Apple AMLR license acceptance in \(path)"
        case let .modelMissing(message):
            return message
        case let .invalidInput(message):
            return message
        case let .metalUnavailable(message):
            return message
        case let .inferenceFailed(message):
            return message
        }
    }
}

private enum DepthPro2Catalog {
    static let fovPackageName = "depthpro2-fov_512x896.mlpackage"

    static let expectedSHA256 = "1d95a062127b46b7d81d393aac28d58b9dec03f5535409267ee32a14ccf984f5"

    static func resolveFOVPackage() throws -> URL {
        let env = ProcessInfo.processInfo.environment
        guard let directory = env["XDREMUX_MODEL_DIR"], directory.hasPrefix("/") else {
            throw DepthPro2Error.modelMissing("Set XDREMUX_MODEL_DIR to an absolute external directory")
        }
        let package = URL(fileURLWithPath: directory, isDirectory: true)
            .appendingPathComponent(fovPackageName, isDirectory: true)
        guard FileManager.default.fileExists(atPath: package.appendingPathComponent("Manifest.json").path) else {
            throw DepthPro2Error.modelMissing("Depth Pro 2 FOV model missing")
        }
        guard env["XDREMUX_ACCEPT_APPLE_AMLR_LICENSE"] == "1" else {
            throw DepthPro2Error.licenseNotAccepted(directory)
        }
        guard try weightsSHA256(for: package) == expectedSHA256 else {
            throw DepthPro2Error.invalidInput("Depth Pro 2 FOV weight digest mismatch")
        }
        return package
    }

    static func weightsSHA256(for packageURL: URL) throws -> String {
        let weightFile = packageURL
            .appendingPathComponent("Data", isDirectory: true)
            .appendingPathComponent("com.apple.CoreML", isDirectory: true)
            .appendingPathComponent("weights", isDirectory: true)
            .appendingPathComponent("weight.bin")
        guard let stream = InputStream(url: weightFile) else {
            throw DepthPro2Error.invalidInput("Cannot open weights file at \(weightFile.path)")
        }
        stream.open()
        defer { stream.close() }
        var hasher = SHA256()
        let bufferSize = 1024 * 1024
        var buffer = [UInt8](repeating: 0, count: bufferSize)
        while true {
            let count = stream.read(&buffer, maxLength: bufferSize)
            if count < 0 {
                throw stream.streamError ?? DepthPro2Error.invalidInput("Failed reading \(weightFile.path)")
            }
            if count == 0 {
                break
            }
            hasher.update(data: buffer.prefix(count))
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}

private final class DepthPro2MetalContext: @unchecked Sendable {
    static let shared: DepthPro2MetalContext? = try? DepthPro2MetalContext()

    let device: MTLDevice
    let queue: MTLCommandQueue
    let textureCache: CVMetalTextureCache
    let sRGBColorSpace: CGColorSpace

    let resizePlanarAntialiasedPipeline: MTLComputePipelineState

    private static let metalShaderSource = """
        #include <metal_stdlib>
        using namespace metal;

        kernel void resize_planar_antialiased(
            texture2d<half, access::read> rgb [[texture(0)]],
            texture2d<half, access::write> planar [[texture(1)]],
            uint2 gid [[thread_position_in_grid]]
        ) {
            uint2 size = uint2(planar.get_width(), planar.get_height() / 3);
            if (gid.x >= size.x || gid.y >= 3 * size.y) return;
            uint channel = gid.y / size.y;
            int2 frame = int2(rgb.get_width(), rgb.get_height());
            int2 crop = min(frame, int2(frame.y * 16 / 9, frame.x * 9 / 16));
            int2 origin = (frame - crop) / 2;
            float2 scale = float2(crop) / float2(size);
            float2 support = max(scale, 1.0);
            float2 centre = scale * (float2(gid.x, gid.y % size.y) + 0.5);
            int2 low = max(int2(centre - support + 0.5), int2(0));
            int2 high = min(int2(centre + support + 0.5), crop);
            float sum = 0.0, total = 0.0;
            for (int y = low.y; y < high.y; y++) {
                float wy = max(1.0 - abs((float(y) - centre.y + 0.5) / support.y), 0.0);
                for (int x = low.x; x < high.x; x++) {
                    float w = wy * max(1.0 - abs((float(x) - centre.x + 0.5) / support.x), 0.0);
                    sum += w * float(rgb.read(uint2(origin + int2(x, y)))[channel]);
                    total += w;
                }
            }
            planar.write(half4(total > 0.0 ? half(sum / total) : 0.0h), gid);
        }
        """

    private init() throws {
        guard let device = MTLCreateSystemDefaultDevice(),
              let queue = device.makeCommandQueue()
        else {
            throw DepthPro2Error.metalUnavailable("MTLCreateSystemDefaultDevice or queue unavailable")
        }
        self.device = device
        self.queue = queue
        let library = try device.makeLibrary(source: Self.metalShaderSource, options: nil)

        var cache: CVMetalTextureCache?
        let cacheStatus = CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, device, nil, &cache)
        guard cacheStatus == kCVReturnSuccess, let cache else {
            throw DepthPro2Error.metalUnavailable("CVMetalTextureCacheCreate failed (\(cacheStatus))")
        }
        self.textureCache = cache

        guard let sRGB = CGColorSpace(name: CGColorSpace.sRGB) else {
            throw DepthPro2Error.metalUnavailable("sRGB CGColorSpace unavailable")
        }
        self.sRGBColorSpace = sRGB
        func makePipeline(_ name: String) throws -> MTLComputePipelineState {
            guard let fn = library.makeFunction(name: name) else {
                throw DepthPro2Error.metalUnavailable("Missing Metal kernel '\(name)'")
            }
            return try device.makeComputePipelineState(function: fn)
        }

        self.resizePlanarAntialiasedPipeline = try makePipeline("resize_planar_antialiased")
    }

    func wrapIOSurfaceTexture(
        _ pixelBuffer: CVPixelBuffer,
        pixelFormat: MTLPixelFormat,
        usage: MTLTextureUsage
    ) throws -> MTLTexture {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: pixelFormat,
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer),
            mipmapped: false
        )
        descriptor.usage = usage
        guard let surface = CVPixelBufferGetIOSurface(pixelBuffer)?.takeUnretainedValue(),
              let texture = device.makeTexture(descriptor: descriptor, iosurface: surface, plane: 0)
        else {
            throw DepthPro2Error.metalUnavailable("CVPixelBuffer is not IOSurface-backed for Metal")
        }
        return texture
    }

    func makeHalfSurface(width: Int, height: Int) throws -> CVPixelBuffer {
        var buffer: CVPixelBuffer?
        let attributes: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [String: Any](),
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_OneComponent16Half,
            attributes as CFDictionary,
            &buffer
        )
        guard status == kCVReturnSuccess, let buffer else {
            throw DepthPro2Error.metalUnavailable("CVPixelBufferCreate half surface failed (\(status))")
        }
        return buffer
    }

    func makeBGRA8Surface(from cgImage: CGImage) throws -> CVPixelBuffer {
        let width = cgImage.width
        let height = cgImage.height
        guard width > 0, height > 0 else {
            throw DepthPro2Error.invalidInput("CGImage has zero dimensions")
        }
        var buffer: CVPixelBuffer?
        let attributes: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [String: Any](),
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferCGImageCompatibilityKey: true,
            kCVPixelBufferCGBitmapContextCompatibilityKey: true,
        ]
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            attributes as CFDictionary,
            &buffer
        )
        guard status == kCVReturnSuccess, let destination = buffer else {
            throw DepthPro2Error.metalUnavailable("CVPixelBufferCreate BGRA8 surface failed (\(status))")
        }

        guard CVPixelBufferLockBaseAddress(destination, []) == kCVReturnSuccess else {
            throw DepthPro2Error.invalidInput("Cannot lock the input surface")
        }
        defer { CVPixelBufferUnlockBaseAddress(destination, []) }
        guard let baseAddress = CVPixelBufferGetBaseAddress(destination) else {
            throw DepthPro2Error.invalidInput("Failed to lock BGRA surface base address")
        }
        let bytesPerRow = CVPixelBufferGetBytesPerRow(destination)
        let bitmapInfo = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        guard let context = CGContext(
            data: baseAddress,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: bytesPerRow,
            space: sRGBColorSpace,
            bitmapInfo: bitmapInfo
        ) else {
            throw DepthPro2Error.invalidInput("Failed to create sRGB bitmap context")
        }
        context.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
        return destination
    }
}

private final class DepthPro2FOVSession {
    let inputWidth: Int
    let inputHeight: Int

    private let model: MLModel
    private let metal: DepthPro2MetalContext
    private let inputBuffer: CVPixelBuffer
    private let planarTexture: MTLTexture
    private let features: MLFeatureProvider

    init(compiled: URL) throws {
        guard let metal = DepthPro2MetalContext.shared else {
            throw DepthPro2Error.metalUnavailable("Metal context initialization failed")
        }
        self.metal = metal
        let config = MLModelConfiguration()
        config.computeUnits = .cpuAndGPU
        let model = try MLModel(contentsOf: compiled, configuration: config)
        self.model = model

        guard let shape = model.modelDescription.inputDescriptionsByName["frame"]?.multiArrayConstraint?.shape,
              shape.map({ $0.intValue }) == [1, 3, 512, 896]
        else {
            throw DepthPro2Error.invalidInput("FOV model missing 'frame' input (1, 3, H, W)")
        }
        self.inputHeight = shape[2].intValue
        self.inputWidth = shape[3].intValue

        self.inputBuffer = try metal.makeHalfSurface(width: inputWidth, height: 3 * inputHeight)
        self.planarTexture = try metal.wrapIOSurfaceTexture(
            inputBuffer,
            pixelFormat: .r16Float,
            usage: .shaderWrite
        )
        let multiArray = MLMultiArray(
            pixelBuffer: inputBuffer,
            shape: [1, 3, inputHeight, inputWidth].map { NSNumber(value: $0) }
        )
        self.features = try MLDictionaryFeatureProvider(dictionary: [
            "frame": MLFeatureValue(multiArray: multiArray),
        ])
    }

    func predictFOVDegrees(cgImage: CGImage) throws -> (hfov: Double, vfov: Double) {
        let bgraBuffer = try metal.makeBGRA8Surface(from: cgImage)
        let srcWidth = CVPixelBufferGetWidth(bgraBuffer)
        let srcHeight = CVPixelBufferGetHeight(bgraBuffer)

        var cvTexture: CVMetalTexture?
        let status = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault,
            metal.textureCache,
            bgraBuffer,
            nil,
            .bgra8Unorm,
            srcWidth,
            srcHeight,
            0,
            &cvTexture
        )
        guard status == kCVReturnSuccess,
              let cvTexture,
              let sourceTexture = CVMetalTextureGetTexture(cvTexture),
              let commands = metal.queue.makeCommandBuffer(),
              let encoder = commands.makeComputeCommandEncoder()
        else {
            throw DepthPro2Error.metalUnavailable("Failed to encode FOV resize Metal command")
        }

        encoder.setComputePipelineState(metal.resizePlanarAntialiasedPipeline)
        encoder.setTexture(sourceTexture, index: 0)
        encoder.setTexture(planarTexture, index: 1)
        encoder.dispatchThreads(
            MTLSize(width: inputWidth, height: 3 * inputHeight, depth: 1),
            threadsPerThreadgroup: MTLSize(width: 16, height: 16, depth: 1)
        )
        encoder.endEncoding()
        commands.commit()
        withExtendedLifetime((bgraBuffer, cvTexture)) { commands.waitUntilCompleted() }
        CVMetalTextureCacheFlush(metal.textureCache, 0)
        if let error = commands.error {
            throw DepthPro2Error.inferenceFailed("FOV preprocess failed: \(error.localizedDescription)")
        }

        let prediction = try model.prediction(from: features)
        guard let fovArray = prediction.featureValue(for: "fov")?.multiArrayValue,
              fovArray.count == 2
        else {
            throw DepthPro2Error.inferenceFailed("FOV model output missing 'fov' array")
        }
        let hfov = fovArray[0].doubleValue
        let vfov = fovArray[1].doubleValue
        guard hfov.isFinite, vfov.isFinite, hfov > 1.0, hfov < 175.0, vfov > 1.0, vfov < 175.0 else {
            throw DepthPro2Error.inferenceFailed("FOV model produced invalid values (\(hfov), \(vfov))")
        }
        return (hfov, vfov)
    }
}

func runDepthPro2CameraEstimate(
    inputPath: String, configuration: DepthPro2CameraRequest?
) throws -> DepthPro2CameraEstimateFacts {
    let count = Int(configuration?.sampleCount ?? 5)
    guard (3...32).contains(count) else {
        throw DepthPro2Error.invalidInput("FOV sampling requires 3 to 32 frames")
    }
    // Keep the synchronous adapter transport. Only the worker accesses AVFoundation.
    final class Output: @unchecked Sendable {
        var result: Result<DepthPro2CameraEstimateFacts, Error>?
    }
    let output = Output()
    let done = DispatchSemaphore(value: 0)
    Task.detached {
        defer { done.signal() }
        do {
            let package = try DepthPro2Catalog.resolveFOVPackage()
            let compiled = try await MLModel.compileModel(at: package)
            defer { try? FileManager.default.removeItem(at: compiled) }
            let session = try DepthPro2FOVSession(compiled: compiled)
            let asset = AVURLAsset(url: URL(fileURLWithPath: inputPath))
            let tracks = try await asset.loadTracks(withMediaType: .video)
            let duration = try await asset.load(.duration)
            guard tracks.count == 1, duration.isNumeric, duration.seconds > 0 else {
                throw DepthPro2Error.invalidInput("Expected a single video track with positive duration")
            }
            let generator = AVAssetImageGenerator(asset: asset)
            generator.appliesPreferredTrackTransform = true
            generator.requestedTimeToleranceBefore = .zero
            generator.requestedTimeToleranceAfter = .zero
            var samples: [DepthPro2CameraEstimateFacts.Sample] = []
            var previous = CMTime.invalid
            for index in 0..<count {
                let requested = CMTimeMultiplyByRatio(duration, multiplier: Int32(2 * index + 1), divisor: Int32(2 * count))
                let (image, time) = try await generator.image(at: requested)
                guard time.isNumeric, time >= .zero, !previous.isValid || time > previous,
                      image.width >= 16, image.height >= 9 else {
                    throw DepthPro2Error.invalidInput("Invalid or repeated FOV frame")
                }
                previous = time
                let (horizontal, vertical) = try session.predictFOVDegrees(cgImage: image)
                samples.append(.init(
                    timeValue: time.value, timescale: time.timescale,
                    imageSize: [image.width, image.height],
                    cropSize: [min(image.width, image.height * 16 / 9), min(image.height, image.width * 9 / 16)],
                    horizontalDegrees: horizontal, verticalDegrees: vertical
                ))
            }
            output.result = .success(.init(weightsSHA256: DepthPro2Catalog.expectedSHA256, samples: samples))
        } catch {
            output.result = .failure(error)
        }
    }
    done.wait()
    guard let result = output.result else {
        throw DepthPro2Error.inferenceFailed("No FOV observations")
    }
    return try result.get()
}
