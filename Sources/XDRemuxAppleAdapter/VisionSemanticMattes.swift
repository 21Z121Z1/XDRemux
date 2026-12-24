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

/// Keep request state local to one ordered clip and one serial execution lane.
/// The three lanes run concurrently with each other, while frames within each
/// lane are visited strictly in presentation order on one thread so stateful
/// Vision requests see a deterministic timeline. `.balanced` avoids the extra
/// hair-matting refinement pass that dominates CPU-only `.accurate` person runs
/// on a 256 px matte thumbnail (measured mask MAD < 0.1/255 on the fixture).
final class LiveFrameVisionObserver {
    private static let personQueue = DispatchQueue(label: "xdremux.live-vision.person", qos: .userInitiated)
    private static let humanQueue = DispatchQueue(label: "xdremux.live-vision.human", qos: .userInitiated)
    private static let skyFaceQueue = DispatchQueue(label: "xdremux.live-vision.sky-face", qos: .userInitiated)

    private let personRequest: VNGeneratePersonSegmentationRequest = {
        let request = VNGeneratePersonSegmentationRequest()
        request.qualityLevel = .balanced
        request.outputPixelFormat = kCVPixelFormatType_OneComponent8
        return request
    }()
    private let humanRequest: VNRequest? = (NSClassFromString("VNGenerateHumanAttributesSegmentationRequest") as? VNRequest.Type)?.init()
    private let skyRequest: VNRequest? = (NSClassFromString("VNGenerateSkySegmentationRequest") as? VNRequest.Type)?.init()
    private let faceRequest = VNDetectFaceRectanglesRequest()

    private final class LaneOutput<T>: @unchecked Sendable {
        private let lock = NSLock()
        private var stored: T?
        func set(_ value: T) {
            lock.lock()
            stored = value
            lock.unlock()
        }
        func get() -> T? {
            lock.lock()
            defer { lock.unlock() }
            return stored
        }
    }

    private final class ErrorBox: @unchecked Sendable {
        private let lock = NSLock()
        private var stored: Error?
        func record(_ error: Error) {
            lock.lock()
            if stored == nil { stored = error }
            lock.unlock()
        }
        func get() -> Error? {
            lock.lock()
            defer { lock.unlock() }
            return stored
        }
    }

    private var warmedUp = false
    private let warmupLock = NSLock()

    private func personItem(
        _ pixelBuffer: CVPixelBuffer,
        matteWidth: Int,
        matteHeight: Int,
        empty: Data
    ) throws -> (Data, Double) {
        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
        let started = ProcessInfo.processInfo.systemUptime
        let handler = VNImageRequestHandler(cvPixelBuffer: pixelBuffer, orientation: .up, options: [:])
        try handler.perform([personRequest])
        let elapsed = ProcessInfo.processInfo.systemUptime - started
        let data: Data = (personRequest.results?.first).map {
            resampleL8PixelBuffer($0.pixelBuffer, targetWidth: matteWidth, targetHeight: matteHeight)
        } ?? empty
        return (data, elapsed)
    }

    private func skinItem(
        _ pixelBuffer: CVPixelBuffer,
        matteWidth: Int,
        matteHeight: Int,
        empty: Data,
        humanRequest: VNRequest
    ) throws -> (Data, Double) {
        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
        let started = ProcessInfo.processInfo.systemUptime
        let handler = VNImageRequestHandler(cvPixelBuffer: pixelBuffer, orientation: .up, options: [:])
        try handler.perform([humanRequest])
        let elapsed = ProcessInfo.processInfo.systemUptime - started
        let obsList = (humanRequest.results ?? []).compactMap { $0 as? VNPixelBufferObservation }
        let data: Data = (obsList.first(where: { $0.featureName == "human_attribute_skin" })).map {
            resampleL8PixelBuffer($0.pixelBuffer, targetWidth: matteWidth, targetHeight: matteHeight)
        } ?? empty
        return (data, elapsed)
    }

    private func skyFaceItem(
        _ pixelBuffer: CVPixelBuffer,
        matteWidth: Int,
        matteHeight: Int,
        empty: Data,
        skyRequest: VNRequest
    ) throws -> (Data, [LiveStyleFaceObservation], Double, Double) {
        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
        let handler = VNImageRequestHandler(cvPixelBuffer: pixelBuffer, orientation: .up, options: [:])
        let skyStart = ProcessInfo.processInfo.systemUptime
        try handler.perform([skyRequest])
        let skyElapsed = ProcessInfo.processInfo.systemUptime - skyStart
        let skyData: Data = (skyRequest.results?.first as? VNPixelBufferObservation).map {
            resampleL8PixelBuffer($0.pixelBuffer, targetWidth: matteWidth, targetHeight: matteHeight)
        } ?? empty

        let faceStart = ProcessInfo.processInfo.systemUptime
        try handler.perform([faceRequest])
        let faceElapsed = ProcessInfo.processInfo.systemUptime - faceStart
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
        return (skyData, faces, skyElapsed, faceElapsed)
    }

    func observeBatch(
        buffersByLane: [[CVPixelBuffer]],
        matteWidth: Int,
        matteHeight: Int
    ) throws -> [LiveFrameVisionObservation] {
        guard buffersByLane.count == 3, let firstLane = buffersByLane.first, !firstLane.isEmpty,
              buffersByLane.allSatisfy({ $0.count == firstLane.count }) else { return [] }
        guard let humanRequest, let skyRequest else {
            throw NSError(
                domain: "XDRemuxAppleAdapter",
                code: 20,
                userInfo: [NSLocalizedDescriptionKey: "Vision human-attributes or sky segmentation is unavailable"]
            )
        }
        let count = firstLane.count
        liveVideoTrace("observeBatch enter count=\(count) matte=\(matteWidth)x\(matteHeight)")
        let empty = Data(count: matteWidth * matteHeight)
        let errorBox = ErrorBox()
        let group = DispatchGroup()

        // Each lane receives its own disjoint IOSurface-backed CVPixelBuffer instances
        // (Vision on macOS requires IOSurface backing) so lanes never share CGImage texture-cache
        // keys or IOSurface objects concurrently. On the first batch
        // of this observer, initialize each model pipeline sequentially on frame 0 before
        // dispatching remaining frames concurrently to avoid concurrent cold-start
        // CoreML/Metal pipeline compilation races on virtualized GPUs.
        var seedPerson: (Data, Double)?
        var seedSkin: (Data, Double)?
        var seedSkyFace: (Data, [LiveStyleFaceObservation], Double, Double)?
        var remainingStart = 0
        warmupLock.lock()
        if !warmedUp {
            do {
                liveVideoTrace("sequential warmup frame 0 begin")
                seedPerson = try personItem(buffersByLane[0][0], matteWidth: matteWidth, matteHeight: matteHeight, empty: empty)
                seedSkin = try skinItem(buffersByLane[1][0], matteWidth: matteWidth, matteHeight: matteHeight, empty: empty, humanRequest: humanRequest)
                seedSkyFace = try skyFaceItem(buffersByLane[2][0], matteWidth: matteWidth, matteHeight: matteHeight, empty: empty, skyRequest: skyRequest)
                warmedUp = true
                remainingStart = 1
                liveVideoTrace("sequential warmup frame 0 end")
            } catch {
                warmupLock.unlock()
                throw error
            }
        }
        warmupLock.unlock()

        let laneRemainder: ([CVPixelBuffer]) -> ArraySlice<CVPixelBuffer> = { lane in lane[remainingStart...] }
        let remainingCount = count - remainingStart

        let personLane = LaneOutput<[(Data, Double)]>()
        Self.personQueue.async(group: group) {
            do {
                var items: [(Data, Double)] = []
                if let seedPerson { items.append(seedPerson) }
                items.reserveCapacity(count)
                for buffer in laneRemainder(buffersByLane[0]) {
                    try autoreleasepool {
                        items.append(try self.personItem(buffer, matteWidth: matteWidth, matteHeight: matteHeight, empty: empty))
                    }
                }
                personLane.set(items)
            } catch {
                errorBox.record(error)
            }
        }

        let skinLane = LaneOutput<[(Data, Double)]>()
        Self.humanQueue.async(group: group) {
            do {
                var items: [(Data, Double)] = []
                if let seedSkin { items.append(seedSkin) }
                items.reserveCapacity(count)
                for buffer in laneRemainder(buffersByLane[1]) {
                    try autoreleasepool {
                        items.append(try self.skinItem(buffer, matteWidth: matteWidth, matteHeight: matteHeight, empty: empty, humanRequest: humanRequest))
                    }
                }
                skinLane.set(items)
            } catch {
                errorBox.record(error)
            }
        }

        let skyFaceLane = LaneOutput<[(Data, [LiveStyleFaceObservation], Double, Double)]>()
        Self.skyFaceQueue.async(group: group) {
            do {
                var items: [(Data, [LiveStyleFaceObservation], Double, Double)] = []
                if let seedSkyFace { items.append(seedSkyFace) }
                items.reserveCapacity(count)
                for buffer in laneRemainder(buffersByLane[2]) {
                    try autoreleasepool {
                        items.append(try self.skyFaceItem(buffer, matteWidth: matteWidth, matteHeight: matteHeight, empty: empty, skyRequest: skyRequest))
                    }
                }
                skyFaceLane.set(items)
            } catch {
                errorBox.record(error)
            }
        }

        group.wait()
        liveVideoTrace("observeBatch group.wait returned remainingCount=\(remainingCount)")
        if let error = errorBox.get() {
            throw error
        }
        guard let persons = personLane.get(), persons.count == count,
              let skins = skinLane.get(), skins.count == count,
              let skies = skyFaceLane.get(), skies.count == count else {
            throw NSError(
                domain: "XDRemuxAppleAdapter",
                code: 21,
                userInfo: [NSLocalizedDescriptionKey: "Vision lane did not produce one observation per frame"]
            )
        }

        var result: [LiveFrameVisionObservation] = []
        result.reserveCapacity(count)
        for index in 0..<count {
            result.append(LiveFrameVisionObservation(
                person: persons[index].0,
                skin: skins[index].0,
                sky: skies[index].0,
                faces: skies[index].1,
                requestSeconds: [
                    "person": persons[index].1,
                    "human": skins[index].1,
                    "sky": skies[index].2,
                    "face": skies[index].3,
                ]
            ))
        }
        return result
    }
}
