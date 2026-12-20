import CoreGraphics
import CoreImage
import CoreVideo
import Foundation
import ImageIO
import Vision

struct VisionSemanticMaskFacts: Encodable {
    let role: String
    let featureName: String?
    let requestClass: String
    let revision: Int
    let width: Int
    let height: Int
    let pixelFormat: UInt32

    enum CodingKeys: String, CodingKey {
        case role
        case featureName = "feature_name"
        case requestClass = "request_class"
        case revision
        case width
        case height
        case pixelFormat = "pixel_format"
    }
}

private let supportedSemanticRoles: Set<String> = [
    "person",
    "skin",
    "hair",
    "teeth",
    "glasses",
    "sky",
]

private let personSegmentationPrimitiveQuality: VNGeneratePersonSegmentationRequest.QualityLevel = .accurate

private func writeSemanticMask(
    _ observation: VNPixelBufferObservation,
    role: String,
    requestClass: String,
    revision: Int,
    outputDirectory: URL
) throws -> VisionSemanticMaskFacts {
    let pixelBuffer = observation.pixelBuffer
    let pixelFormat = CVPixelBufferGetPixelFormatType(pixelBuffer)
    guard pixelFormat == kCVPixelFormatType_OneComponent8 else {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 1,
            userInfo: [NSLocalizedDescriptionKey: "Vision \(role) mask is not L008"]
        )
    }

    CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
    guard let baseAddress = CVPixelBufferGetBaseAddress(pixelBuffer) else {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 2,
            userInfo: [NSLocalizedDescriptionKey: "Vision \(role) mask has no readable base address"]
        )
    }

    let width = CVPixelBufferGetWidth(pixelBuffer)
    let height = CVPixelBufferGetHeight(pixelBuffer)
    let bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer)
    guard width > 0, height > 0 else {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 3,
            userInfo: [NSLocalizedDescriptionKey: "Vision \(role) mask has invalid geometry"]
        )
    }

    let source = baseAddress.assumingMemoryBound(to: UInt8.self)
    var raw = Data(count: width * height)
    raw.withUnsafeMutableBytes { destinationBytes in
        guard let destination = destinationBytes.bindMemory(to: UInt8.self).baseAddress else {
            return
        }
        for y in 0..<height {
            destination
                .advanced(by: y * width)
                .update(from: source.advanced(by: y * bytesPerRow), count: width)
        }
    }
    try raw.write(
        to: outputDirectory.appendingPathComponent("\(role).l8"),
        options: .atomic
    )

    return VisionSemanticMaskFacts(
        role: role,
        featureName: observation.featureName,
        requestClass: requestClass,
        revision: revision,
        width: width,
        height: height,
        pixelFormat: pixelFormat
    )
}

func generateVisionSemanticMattes(
    inputPath: String,
    outputPath: String,
    roles: [String],
    orientationOverride: UInt32?
) throws -> [VisionSemanticMaskFacts] {
    let selectedRoles = Set(roles)
    guard !selectedRoles.isEmpty,
          selectedRoles.count == roles.count,
          selectedRoles.isSubset(of: supportedSemanticRoles) else {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 4,
            userInfo: [NSLocalizedDescriptionKey: "semantic roles are empty, duplicated, or unsupported"]
        )
    }

    let inputURL = URL(fileURLWithPath: inputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 5,
            userInfo: [NSLocalizedDescriptionKey: "Vision cannot decode input \(inputPath)"]
        )
    }
    let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
    let metadataOrientation = (properties?[kCGImagePropertyOrientation] as? NSNumber)?.uint32Value ?? 1
    let orientationRaw = orientationOverride ?? metadataOrientation
    guard let orientation = CGImagePropertyOrientation(rawValue: orientationRaw),
          (1...8).contains(orientationRaw) else {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 6,
            userInfo: [NSLocalizedDescriptionKey: "Vision orientation must be 1 through 8"]
        )
    }

    let outputDirectory = URL(fileURLWithPath: outputPath, isDirectory: true)
    try FileManager.default.createDirectory(
        at: outputDirectory,
        withIntermediateDirectories: true
    )

    let humanRoles: Set<String> = ["skin", "hair", "teeth"]
    let needsHumanAttributes = !selectedRoles.isDisjoint(with: humanRoles)
    let humanAttributesRequest: VNRequest? = needsHumanAttributes
        ? (NSClassFromString("VNGenerateHumanAttributesSegmentationRequest") as? VNRequest.Type)?.init()
        : nil
    if needsHumanAttributes && humanAttributesRequest == nil {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 7,
            userInfo: [NSLocalizedDescriptionKey: "VNGenerateHumanAttributesSegmentationRequest is unavailable"]
        )
    }

    let personRequest: VNGeneratePersonSegmentationRequest? = selectedRoles.contains("person")
        ? makePersonSegmentationRequest()
        : nil

    let glassesRequest: VNRequest? = selectedRoles.contains("glasses")
        ? (NSClassFromString("VNGenerateGlassesSegmentationRequest") as? VNRequest.Type)?.init()
        : nil
    if selectedRoles.contains("glasses") && glassesRequest == nil {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 8,
            userInfo: [NSLocalizedDescriptionKey: "VNGenerateGlassesSegmentationRequest is unavailable"]
        )
    }

    let skyRequest: VNRequest? = selectedRoles.contains("sky")
        ? (NSClassFromString("VNGenerateSkySegmentationRequest") as? VNRequest.Type)?.init()
        : nil
    if selectedRoles.contains("sky") && skyRequest == nil {
        throw NSError(
            domain: "XDRemuxAppleAdapter",
            code: 9,
            userInfo: [NSLocalizedDescriptionKey: "VNGenerateSkySegmentationRequest is unavailable"]
        )
    }

    let requests = [humanAttributesRequest, personRequest, glassesRequest, skyRequest].compactMap { $0 }
    // Keep heterogeneous segmentation requests out of Vision's compound
    // request path. On macOS 27 that path has produced an internal
    // EXC_BAD_ACCESS in VNGenerateSemanticSegmentationCompoundRequest.
    // Perform each request separately while sharing the decoded image and
    // orientation through a single handler for this photo.
    let handler = VNImageRequestHandler(
        cgImage: image,
        orientation: orientation,
        options: [:]
    )
    try performVisionRequests(requests) { requestBatch in
        try handler.perform(requestBatch)
    }

    var masks: [VisionSemanticMaskFacts] = []
    if let humanAttributesRequest {
        let observations = humanAttributesRequest.results?
            .compactMap { $0 as? VNPixelBufferObservation } ?? []
        let byFeatureName = Dictionary(
            uniqueKeysWithValues: observations.compactMap { observation in
                observation.featureName.map { ($0, observation) }
            }
        )
        for (featureName, role) in [
            ("human_attribute_skin", "skin"),
            ("human_attribute_hair", "hair"),
            ("human_attribute_teeth", "teeth"),
        ] where selectedRoles.contains(role) {
            guard let observation = byFeatureName[featureName] else {
                throw NSError(
                    domain: "XDRemuxAppleAdapter",
                    code: 10,
                    userInfo: [NSLocalizedDescriptionKey: "Vision returned no \(featureName) observation"]
                )
            }
            masks.append(
                try writeSemanticMask(
                    observation,
                    role: role,
                    requestClass: "VNGenerateHumanAttributesSegmentationRequest",
                    revision: humanAttributesRequest.revision,
                    outputDirectory: outputDirectory
                )
            )
        }
    }

    if let personRequest {
        guard let observation = personRequest.results?.first else {
            throw NSError(
                domain: "XDRemuxAppleAdapter",
                code: 11,
                userInfo: [NSLocalizedDescriptionKey: "Vision returned no person observation"]
            )
        }
        masks.append(
            try writeSemanticMask(
                observation,
                role: "person",
                requestClass: "VNGeneratePersonSegmentationRequest",
                revision: personRequest.revision,
                outputDirectory: outputDirectory
            )
        )
    }

    if let glassesRequest {
        guard let observation = glassesRequest.results?.first as? VNPixelBufferObservation else {
            throw NSError(
                domain: "XDRemuxAppleAdapter",
                code: 12,
                userInfo: [NSLocalizedDescriptionKey: "Vision returned no glasses observation"]
            )
        }
        masks.append(
            try writeSemanticMask(
                observation,
                role: "glasses",
                requestClass: "VNGenerateGlassesSegmentationRequest",
                revision: glassesRequest.revision,
                outputDirectory: outputDirectory
            )
        )
    }

    if let skyRequest {
        guard let observation = skyRequest.results?.first as? VNPixelBufferObservation else {
            throw NSError(
                domain: "XDRemuxAppleAdapter",
                code: 13,
                userInfo: [NSLocalizedDescriptionKey: "Vision returned no sky observation"]
            )
        }
        masks.append(
            try writeSemanticMask(
                observation,
                role: "sky",
                requestClass: "VNGenerateSkySegmentationRequest",
                revision: skyRequest.revision,
                outputDirectory: outputDirectory
            )
        )
    }

    return masks.sorted { $0.role < $1.role }
}

private func makePersonSegmentationRequest() -> VNGeneratePersonSegmentationRequest {
    let personRequest: VNGeneratePersonSegmentationRequest? = VNGeneratePersonSegmentationRequest()
    personRequest?.qualityLevel = personSegmentationPrimitiveQuality
    personRequest?.outputPixelFormat = kCVPixelFormatType_OneComponent8
    return personRequest!
}

struct LiveStyleFaceObservation: Encodable {
    let bboxXywh: [Double]
    let confidence: Double
    let pitchDeg: Double
    let yawDeg: Double
    let rollDeg: Double
}

struct LiveFrameVisionObservation {
    let person: Data
    let skin: Data
    let sky: Data
    let faces: [LiveStyleFaceObservation]
    let requestSeconds: [String: Double]
}

private func resampleL8PixelBuffer(
    _ pixelBuffer: CVPixelBuffer,
    targetWidth: Int,
    targetHeight: Int
) -> Data {
    let pixelFormat = CVPixelBufferGetPixelFormatType(pixelBuffer)
    guard pixelFormat == kCVPixelFormatType_OneComponent8 else {
        return Data(count: targetWidth * targetHeight)
    }
    CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
    guard let baseAddress = CVPixelBufferGetBaseAddress(pixelBuffer) else {
        return Data(count: targetWidth * targetHeight)
    }
    let srcW = CVPixelBufferGetWidth(pixelBuffer)
    let srcH = CVPixelBufferGetHeight(pixelBuffer)
    let stride = CVPixelBufferGetBytesPerRow(pixelBuffer)
    guard srcW > 0, srcH > 0 else {
        return Data(count: targetWidth * targetHeight)
    }
    let src = baseAddress.assumingMemoryBound(to: UInt8.self)
    var out = Data(count: targetWidth * targetHeight)
    out.withUnsafeMutableBytes { dstBytes in
        guard let dst = dstBytes.bindMemory(to: UInt8.self).baseAddress else { return }
        for y in 0..<targetHeight {
            let fy = (Double(y) + 0.5) * Double(srcH) / Double(targetHeight) - 0.5
            let y0 = max(0, min(srcH - 1, Int(floor(fy))))
            let y1 = min(srcH - 1, y0 + 1)
            let wy = max(0.0, min(1.0, fy - Double(y0)))
            let row0 = src.advanced(by: y0 * stride)
            let row1 = src.advanced(by: y1 * stride)
            for x in 0..<targetWidth {
                let fx = (Double(x) + 0.5) * Double(srcW) / Double(targetWidth) - 0.5
                let x0 = max(0, min(srcW - 1, Int(floor(fx))))
                let x1 = min(srcW - 1, x0 + 1)
                let wx = max(0.0, min(1.0, fx - Double(x0)))
                let top = Double(row0[x0]) * (1.0 - wx) + Double(row0[x1]) * wx
                let bot = Double(row1[x0]) * (1.0 - wx) + Double(row1[x1]) * wx
                let val = top * (1.0 - wy) + bot * wy
                dst[y * targetWidth + x] = UInt8(max(0, min(255, Int(val.rounded()))))
            }
        }
    }
    return out
}

/// Keep request state local to one ordered clip. Each request executes in its
/// own singleton `VNImageRequestHandler` so requests overlap across cores
/// without entering Vision's compound segmentation path.
final class LiveFrameVisionObserver {
    private let personRequest = makePersonSegmentationRequest()
    private let humanRequest = (NSClassFromString("VNGenerateHumanAttributesSegmentationRequest") as? VNRequest.Type)?.init()
    private let skyRequest = (NSClassFromString("VNGenerateSkySegmentationRequest") as? VNRequest.Type)?.init()
    private let faceRequest = VNDetectFaceRectanglesRequest()

    func observe(
        image: CGImage,
        matteWidth: Int,
        matteHeight: Int
    ) throws -> LiveFrameVisionObservation {
        guard let humanRequest, let skyRequest else {
            throw NSError(
                domain: "XDRemuxAppleAdapter",
                code: 20,
                userInfo: [NSLocalizedDescriptionKey: "Vision human-attributes or sky segmentation is unavailable"]
            )
        }
        let entries: [(String, VNRequest)] = [
            ("human", humanRequest),
            ("person", personRequest),
            ("sky", skyRequest),
            ("face", faceRequest),
        ]
        let group = DispatchGroup()
        let lock = NSLock()
        var firstError: Error?
        var requestSeconds: [String: Double] = [:]
        for (name, request) in entries {
            DispatchQueue.global(qos: .userInitiated).async(group: group) {
                let started = ProcessInfo.processInfo.systemUptime
                do {
                    try autoreleasepool {
                        let handler = VNImageRequestHandler(cgImage: image, orientation: .up, options: [:])
                        try handler.perform([request])
                    }
                    let elapsed = ProcessInfo.processInfo.systemUptime - started
                    lock.lock()
                    requestSeconds[name] = elapsed
                    lock.unlock()
                } catch {
                    lock.lock()
                    if firstError == nil {
                        firstError = error
                    }
                    lock.unlock()
                }
            }
        }
        group.wait()
        if let firstError {
            throw firstError
        }

        let empty = Data(count: matteWidth * matteHeight)
        let personData: Data = {
            guard let obs = personRequest.results?.first else { return empty }
            return resampleL8PixelBuffer(obs.pixelBuffer, targetWidth: matteWidth, targetHeight: matteHeight)
        }()
        let skinData: Data = {
            let obsList = humanRequest.results?.compactMap { $0 as? VNPixelBufferObservation } ?? []
            guard let obs = obsList.first(where: { $0.featureName == "human_attribute_skin" }) else {
                return empty
            }
            return resampleL8PixelBuffer(obs.pixelBuffer, targetWidth: matteWidth, targetHeight: matteHeight)
        }()
        let skyData: Data = {
            guard let obs = skyRequest.results?.first as? VNPixelBufferObservation else { return empty }
            return resampleL8PixelBuffer(obs.pixelBuffer, targetWidth: matteWidth, targetHeight: matteHeight)
        }()
        let faces: [LiveStyleFaceObservation] = (faceRequest.results ?? []).map { face in
            let box = face.boundingBox
            // Vision boundingBox origin is lower-left; normalize to upper-left [x, y, w, h].
            let yTop = max(0.0, min(1.0, 1.0 - Double(box.origin.y + box.size.height)))
            let pitchDeg = (face.pitch?.doubleValue ?? 0.0) * 180.0 / Double.pi
            let yawDeg = (face.yaw?.doubleValue ?? 0.0) * 180.0 / Double.pi
            let rollDeg = (face.roll?.doubleValue ?? 0.0) * 180.0 / Double.pi
            return LiveStyleFaceObservation(
                bboxXywh: [Double(box.origin.x), yTop, Double(box.size.width), Double(box.size.height)],
                confidence: Double(face.confidence),
                pitchDeg: pitchDeg,
                yawDeg: yawDeg,
                rollDeg: rollDeg
            )
        }
        return LiveFrameVisionObservation(
            person: personData,
            skin: skinData,
            sky: skyData,
            faces: faces,
            requestSeconds: requestSeconds
        )
    }
}
