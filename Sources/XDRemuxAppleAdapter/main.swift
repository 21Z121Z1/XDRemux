import Dispatch
import Foundation
import ImageIO
import UniformTypeIdentifiers
import Darwin
import XDStylesNative
import XDCinematicNative

#if !arch(arm64)
#error("XDRemux Apple adapter requires arm64 and macOS 27 or newer")
#endif

private let nativeProductHostIsSupported = ProcessInfo.processInfo.isOperatingSystemAtLeast(
    OperatingSystemVersion(majorVersion: 27, minorVersion: 0, patchVersion: 0)
)

private let schemaVersion = 2
private let persistentTransportArgument = "--persistent-json-lines"
private let maxTransportFrameBytes = 8 * 1024 * 1024
private let transportReadChunkBytes = 64 * 1024

private struct AdapterRequest: Decodable {
    let schemaVersion: Int
    let operation: String
    let inputPath: String?
    let outputPath: String?
    let roles: [String]?
    let orientation: UInt32?
    let auxiliaryPayloads: [AuxiliaryPayloadRequest]?
    let makerAppleIntegerDictionaries: [String: [String: Int64]]?
    let edgePreserveUpsample: EdgePreserveUpsampleRequest?
    let renderL8: RenderL8Request?
    let portraitCarrierPath: String?
    let metadataSourcePath: String?
    let lossyQuality: Double?
    let primaryMetadataXMPPath: String?
    let videoToolboxMain10: VideoToolboxMain10Request?
    let cinematicEnvelope: CinematicEnvelopeRequest?
    let texture: TexturePrimitiveRequest?
    let systemHeifHdr: SystemHeifHdrRequest?
    let matteOutputDir: String?

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case operation
        case inputPath = "input_path"
        case outputPath = "output_path"
        case roles
        case orientation
        case auxiliaryPayloads = "auxiliary_payloads"
        case makerAppleIntegerDictionaries = "maker_apple_integer_dictionaries"
        case edgePreserveUpsample = "edge_preserve_upsample"
        case renderL8 = "render_l8"
        case portraitCarrierPath = "portrait_carrier_path"
        case metadataSourcePath = "metadata_source_path"
        case lossyQuality = "lossy_quality"
        case primaryMetadataXMPPath = "primary_metadata_xmp_path"
        case videoToolboxMain10 = "video_toolbox_main10"
        case cinematicEnvelope = "cinematic_envelope"
        case texture
        case systemHeifHdr = "system_heif_hdr"
        case matteOutputDir = "matte_output_dir"
    }
}

private struct SystemHeifHdrRequest: Decodable {
    let sdrPath: String?
    let hdrPath: String?
    let readbackPath: String
    let width: UInt32?
    let height: UInt32?
    let contentHeadroom: Float?
    let gainMapAsRgb: Bool?

    enum CodingKeys: String, CodingKey {
        case sdrPath = "sdr_path"
        case hdrPath = "hdr_path"
        case readbackPath = "readback_path"
        case width
        case height
        case contentHeadroom = "content_headroom"
        case gainMapAsRgb = "gain_map_as_rgb"
    }
}

private struct CinematicEnvelopeRequest: Decodable {
    let focalLength35mm: Float
    let aperture: Float

    enum CodingKeys: String, CodingKey {
        case focalLength35mm = "focal_length_35mm"
        case aperture
    }
}

private struct EdgePreserveUpsampleRequest: Decodable {
    let smallMaskPath: String
    let smallWidth: UInt32
    let smallHeight: UInt32
    let targetWidth: UInt32
    let targetHeight: UInt32
    let spatialSigma: Float
    let lumaSigma: Float

    enum CodingKeys: String, CodingKey {
        case smallMaskPath = "small_mask_path"
        case smallWidth = "small_width"
        case smallHeight = "small_height"
        case targetWidth = "target_width"
        case targetHeight = "target_height"
        case spatialSigma = "spatial_sigma"
        case lumaSigma = "luma_sigma"
    }
}

private struct RenderL8Request: Decodable {
    let maskPath: String
    let sourceWidth: UInt32
    let sourceHeight: UInt32
    let targetWidth: UInt32
    let targetHeight: UInt32
    let orientation: UInt32

    enum CodingKeys: String, CodingKey {
        case maskPath = "mask_path"
        case sourceWidth = "source_width"
        case sourceHeight = "source_height"
        case targetWidth = "target_width"
        case targetHeight = "target_height"
        case orientation
    }
}

private struct AuxiliaryPayloadRequest: Decodable {
    let kind: String
    let dataPath: String
    let width: UInt32
    let height: UInt32
    let bytesPerRow: UInt32
    let pixelFormat: UInt32
    let orientation: UInt32?
    let namespaces: [MetadataNamespaceRequest]
    let metadata: [MetadataTagRequest]

    enum CodingKeys: String, CodingKey {
        case kind
        case dataPath = "data_path"
        case width
        case height
        case bytesPerRow = "bytes_per_row"
        case pixelFormat = "pixel_format"
        case orientation
        case namespaces
        case metadata
    }
}

private struct MetadataNamespaceRequest: Decodable {
    let uri: String
    let prefix: String
}

private struct MetadataTagRequest: Decodable {
    let path: String
    let text: String?
    let numbers: [Double]?
}

private struct AuxiliaryFacts: Encodable {
    let isoGainMap: Bool
    let disparity: Bool
    let portraitEffectsMatte: Bool
    let skinMatte: Bool
    let hairMatte: Bool
    let teethMatte: Bool
    let glassesMatte: Bool
    let focusMetadata: Bool

    enum CodingKeys: String, CodingKey {
        case isoGainMap = "iso_gain_map"
        case disparity
        case portraitEffectsMatte = "portrait_effects_matte"
        case skinMatte = "skin_matte"
        case hairMatte = "hair_matte"
        case teethMatte = "teeth_matte"
        case glassesMatte = "glasses_matte"
        case focusMetadata = "focus_metadata"
    }
}

private struct GainMapFacts: Encodable {
    let pixelFormat: UInt32
    let width: Int
    let height: Int

    enum CodingKeys: String, CodingKey {
        case pixelFormat = "pixel_format"
        case width
        case height
    }
}

private struct ImageProperties: Encodable {
    let width: Int
    let height: Int
    let orientation: UInt32?
    let focalLengthMM: Double?
    let focalLengthIn35mmFilm: Double?
    let digitalZoomRatio: Double?
    let lensModel: String?
    let fNumber: Double?
    let makerAppleIntegerDictionaries: [String: [String: Int64]]

    enum CodingKeys: String, CodingKey {
        case width
        case height
        case orientation
        case focalLengthMM = "focal_length_mm"
        case focalLengthIn35mmFilm = "focal_length_in_35mm_film"
        case digitalZoomRatio = "digital_zoom_ratio"
        case lensModel = "lens_model"
        case fNumber = "f_number"
        case makerAppleIntegerDictionaries = "maker_apple_integer_dictionaries"
    }
}

private struct StylePropertiesFacts: Encodable {
    let frameworkLoaded: Bool
    let classAvailable: Bool
    let parseSucceeded: Bool
    let styleDataLength: Int
    let readbackWritten: Bool

    enum CodingKeys: String, CodingKey {
        case frameworkLoaded = "framework_loaded"
        case classAvailable = "class_available"
        case parseSucceeded = "parse_succeeded"
        case styleDataLength = "style_data_length"
        case readbackWritten = "readback_written"
    }
}

private struct CinematicEnvelopeFacts: Encodable {
    let outputPath: String
    let processedFrames: Int
    let focalLength35mm: Float
    let aperture: Float
    let disparityTrackWritten: Bool
    let generatedByAppleProviderAndRefiner: Bool

    enum CodingKeys: String, CodingKey {
        case outputPath = "output_path"
        case processedFrames = "processed_frames"
        case focalLength35mm = "focal_length_35mm"
        case aperture
        case disparityTrackWritten = "disparity_track_written"
        case generatedByAppleProviderAndRefiner = "generated_by_apple_provider_and_refiner"
    }
}

private struct AdapterResponse: Encodable {
    let schemaVersion: Int
    let capabilities: [String]?
    let auxiliary: AuxiliaryFacts?
    let gainMap: GainMapFacts?
    let imageProperties: ImageProperties?
    let semanticMasks: [VisionSemanticMaskFacts]?
    let styleProperties: StylePropertiesFacts?
    let liveStyleVideo: LiveStyleVideoFacts?
    let videoToolboxMain10: VideoToolboxMain10Facts?
    let sceneClassification: VisionSceneClassificationFacts?
    let cinematicEnvelope: CinematicEnvelopeFacts?
    let systemHeifHdr: SystemHeifHdrFacts?

    init(
        schemaVersion: Int,
        capabilities: [String]?,
        auxiliary: AuxiliaryFacts?,
        gainMap: GainMapFacts?,
        imageProperties: ImageProperties?,
        semanticMasks: [VisionSemanticMaskFacts]?,
        styleProperties: StylePropertiesFacts? = nil,
        liveStyleVideo: LiveStyleVideoFacts? = nil,
        videoToolboxMain10: VideoToolboxMain10Facts? = nil,
        sceneClassification: VisionSceneClassificationFacts? = nil,
        cinematicEnvelope: CinematicEnvelopeFacts? = nil,
        systemHeifHdr: SystemHeifHdrFacts? = nil
    ) {
        self.schemaVersion = schemaVersion
        self.capabilities = capabilities
        self.auxiliary = auxiliary
        self.gainMap = gainMap
        self.imageProperties = imageProperties
        self.semanticMasks = semanticMasks
        self.styleProperties = styleProperties
        self.liveStyleVideo = liveStyleVideo
        self.videoToolboxMain10 = videoToolboxMain10
        self.sceneClassification = sceneClassification
        self.cinematicEnvelope = cinematicEnvelope
        self.systemHeifHdr = systemHeifHdr
    }

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case capabilities
        case auxiliary
        case gainMap = "gain_map"
        case imageProperties = "image_properties"
        case semanticMasks = "semantic_masks"
        case styleProperties = "style_properties"
        case liveStyleVideo = "live_style_video"
        case videoToolboxMain10 = "video_toolbox_main10"
        case sceneClassification = "scene_classification"
        case cinematicEnvelope = "cinematic_envelope"
        case systemHeifHdr = "system_heif_hdr"
    }
}

private func fail(_ message: String, status: Int32 = 2) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(status)
}

private func hasAuxiliary(_ type: CFString, source: CGImageSource) -> Bool {
    CGImageSourceCopyAuxiliaryDataInfoAtIndex(source, 0, type) != nil
}

private func hasFocusMetadata(source: CGImageSource) -> Bool {
    guard let metadata = CGImageSourceCopyMetadataAtIndex(source, 0, nil),
          let xmp = CGImageMetadataCreateXMPData(metadata, nil) as Data? else {
        return false
    }
    return xmp.range(of: Data("<mwg-rs:Type>Focus</mwg-rs:Type>".utf8)) != nil
}

private func imageIOAuxiliaryFacts(inputPath: String) -> AuxiliaryFacts {
    let inputURL = URL(fileURLWithPath: inputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil) else {
        fail("ImageIO cannot open input \(inputPath)", status: 1)
    }
    return AuxiliaryFacts(
        isoGainMap: hasAuxiliary(kCGImageAuxiliaryDataTypeISOGainMap, source: source),
        disparity: hasAuxiliary(kCGImageAuxiliaryDataTypeDisparity, source: source),
        portraitEffectsMatte: hasAuxiliary(kCGImageAuxiliaryDataTypePortraitEffectsMatte, source: source),
        skinMatte: hasAuxiliary(kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte, source: source),
        hairMatte: hasAuxiliary(kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte, source: source),
        teethMatte: hasAuxiliary(kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte, source: source),
        glassesMatte: hasAuxiliary(kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte, source: source),
        focusMetadata: hasFocusMetadata(source: source)
    )
}

private func fourCC(_ string: String) -> UInt32? {
    let bytes = Array(string.utf8)
    guard bytes.count == 4 else { return nil }
    return bytes.reduce(UInt32(0)) { ($0 << 8) | UInt32($1) }
}

private func pixelFormat(_ value: Any?) -> UInt32? {
    if let number = value as? NSNumber {
        return number.uint32Value
    }
    if let string = value as? String {
        return fourCC(string)
    }
    return nil
}

private func imageIOGainMapFacts(inputPath: String) -> GainMapFacts {
    let inputURL = URL(fileURLWithPath: inputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          CGImageSourceCreateImageAtIndex(source, 0, nil) != nil,
          let auxiliary = CGImageSourceCopyAuxiliaryDataInfoAtIndex(
              source,
              0,
              kCGImageAuxiliaryDataTypeISOGainMap
          ) as? [CFString: Any],
          let description = auxiliary[kCGImageAuxiliaryDataInfoDataDescription] as? [CFString: Any],
          let rawPixelFormat = pixelFormat(description[kCGImagePropertyPixelFormat]),
          let width = (description[kCGImagePropertyWidth] as? NSNumber)?.intValue,
          let height = (description[kCGImagePropertyHeight] as? NSNumber)?.intValue,
          width > 0,
          height > 0 else {
        fail("ImageIO cannot read ISO Gain Map facts from \(inputPath)", status: 1)
    }
    return GainMapFacts(pixelFormat: rawPixelFormat, width: width, height: height)
}

// Report numeric dictionary cells without interpreting their product meaning.
private func makerAppleIntegerDictionaries(_ properties: [CFString: Any]) -> [String: [String: Int64]] {
    guard let maker = properties[kCGImagePropertyMakerAppleDictionary] as? NSDictionary else {
        return [:]
    }
    var result: [String: [String: Int64]] = [:]
    for (tag, value) in maker {
        guard let dictionary = value as? NSDictionary else { continue }
        var integers: [String: Int64] = [:]
        for (key, value) in dictionary {
            guard let number = value as? NSNumber,
                  number.doubleValue.isFinite,
                  number.doubleValue == Double(number.int64Value) else { continue }
            integers[String(describing: key)] = number.int64Value
        }
        if !integers.isEmpty {
            result[String(describing: tag)] = integers
        }
    }
    return result
}

private func imageIOImageProperties(inputPath: String) -> ImageProperties {
    let inputURL = URL(fileURLWithPath: inputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
          let width = (properties[kCGImagePropertyPixelWidth] as? NSNumber)?.intValue,
          let height = (properties[kCGImagePropertyPixelHeight] as? NSNumber)?.intValue,
          width > 0,
          height > 0 else {
        fail("ImageIO cannot read image properties from \(inputPath)", status: 1)
    }
    let exif = properties[kCGImagePropertyExifDictionary] as? [CFString: Any] ?? [:]
    return ImageProperties(
        width: width,
        height: height,
        orientation: (properties[kCGImagePropertyOrientation] as? NSNumber)?.uint32Value,
        focalLengthMM: (exif[kCGImagePropertyExifFocalLength] as? NSNumber)?.doubleValue,
        focalLengthIn35mmFilm: (exif[kCGImagePropertyExifFocalLenIn35mmFilm] as? NSNumber)?.doubleValue,
        digitalZoomRatio: (exif[kCGImagePropertyExifDigitalZoomRatio] as? NSNumber)?.doubleValue,
        lensModel: exif[kCGImagePropertyExifLensModel] as? String,
        fNumber: (exif[kCGImagePropertyExifFNumber] as? NSNumber)?.doubleValue,
        makerAppleIntegerDictionaries: makerAppleIntegerDictionaries(properties)
    )
}

private typealias SemanticStyleFactory = @convention(c) (
    AnyObject,
    Selector,
    AnyObject,
    UnsafeMutablePointer<NSError?>?
) -> AnyObject?

private typealias ObjectiveCObjectGetter = @convention(c) (
    AnyObject,
    Selector
) -> AnyObject?

private func semanticStylePropertiesFacts(
    inputPath: String,
    readbackPath: String
) throws -> StylePropertiesFacts {
    let metadata = try Data(
        contentsOf: URL(fileURLWithPath: inputPath),
        options: [.mappedIfSafe]
    )
    let framework = dlopen(
        "/System/Library/PrivateFrameworks/NeutrinoCore.framework/NeutrinoCore",
        RTLD_NOW
    )
    defer {
        if let framework {
            dlclose(framework)
        }
    }
    guard let framework else {
        return StylePropertiesFacts(
            frameworkLoaded: false,
            classAvailable: false,
            parseSucceeded: false,
            styleDataLength: 0,
            readbackWritten: false
        )
    }
    _ = framework
    let propertiesClass: AnyClass? = NSClassFromString("_NUSemanticStyleProperties")
    guard let propertiesClass,
          let messageSymbol = dlsym(framework, "objc_msgSend") else {
        return StylePropertiesFacts(
            frameworkLoaded: true,
            classAvailable: propertiesClass != nil,
            parseSucceeded: false,
            styleDataLength: 0,
            readbackWritten: false
        )
    }

    let factory = unsafeBitCast(messageSymbol, to: SemanticStyleFactory.self)
    var error: NSError?
    let properties = factory(
        propertiesClass as AnyObject,
        NSSelectorFromString("semanticStylePropertiesFromImageMetadata:error:"),
        metadata as NSData,
        &error
    )
    guard let properties,
          let getterSymbol = dlsym(framework, "objc_msgSend") else {
        return StylePropertiesFacts(
            frameworkLoaded: true,
            classAvailable: true,
            parseSucceeded: false,
            styleDataLength: 0,
            readbackWritten: false
        )
    }
    let getter = unsafeBitCast(getterSymbol, to: ObjectiveCObjectGetter.self)
    let styleData = getter(properties, NSSelectorFromString("styleData")) as? NSData
    let readbackWritten = styleData?.write(
        toFile: readbackPath,
        atomically: true
    ) ?? false
    return StylePropertiesFacts(
        frameworkLoaded: true,
        classAvailable: true,
        parseSucceeded: styleData != nil,
        styleDataLength: styleData?.length ?? 0,
        readbackWritten: readbackWritten
    )
}

private func auxiliaryType(for kind: String) -> CFString {
    switch kind {
    case "disparity":
        return kCGImageAuxiliaryDataTypeDisparity
    case "portrait-effects-matte":
        return kCGImageAuxiliaryDataTypePortraitEffectsMatte
    case "skin-matte":
        return kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte
    case "hair-matte":
        return kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte
    case "teeth-matte":
        return kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte
    case "glasses-matte":
        return kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte
    case "sky-matte":
        return kCGImageAuxiliaryDataTypeSemanticSegmentationSkyMatte
    default:
        fail("unsupported ImageIO auxiliary kind \(kind)")
    }
}

private func makeAuxiliaryMetadata(_ payload: AuxiliaryPayloadRequest) -> CGMutableImageMetadata {
    let metadata = CGImageMetadataCreateMutable()
    for namespace in payload.namespaces {
        var error: Unmanaged<CFError>?
        guard CGImageMetadataRegisterNamespaceForPrefix(
            metadata,
            namespace.uri as CFString,
            namespace.prefix as CFString,
            &error
        ) else {
            let detail = error.map { String(describing: $0.takeRetainedValue()) } ?? "unknown error"
            fail("unable to register metadata namespace \(namespace.prefix): \(detail)")
        }
    }

    for tag in payload.metadata {
        let value: CFTypeRef
        switch (tag.text, tag.numbers) {
        case let (text?, nil):
            value = text as CFString
        case let (nil, numbers?):
            value = numbers.map(NSNumber.init(value:)) as CFArray
        default:
            fail("metadata tag \(tag.path) must contain exactly one value representation")
        }
        guard CGImageMetadataSetValueWithPath(metadata, nil, tag.path as CFString, value) else {
            fail("unable to set metadata \(tag.path)")
        }
    }
    return metadata
}

private func imageIOWriteAuxiliary(
    inputPath: String,
    outputPath: String,
    payloads: [AuxiliaryPayloadRequest],
    makerAppleIntegerDictionaries: [String: [String: Int64]],
    heicQuality: Double?
) throws {
    guard !payloads.isEmpty else {
        fail("imageio-write-auxiliary requires at least one auxiliary payload")
    }
    let inputURL = URL(fileURLWithPath: inputPath)
    let outputURL = URL(fileURLWithPath: outputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          let sourceType = CGImageSourceGetType(source),
          let destination = CGImageDestinationCreateWithURL(
              outputURL as CFURL,
              heicQuality == nil ? sourceType : UTType.heic.identifier as CFString,
              1,
              nil
          ) else {
        fail("ImageIO cannot create auxiliary destination for \(outputPath)", status: 1)
    }

    var imageOptions: [CFString: Any] = [
        kCGImageDestinationPreserveGainMap: heicQuality == nil,
    ]
    if let quality = heicQuality {
        guard (0.0...1.0).contains(quality) else { fail("invalid HEIC quality") }
        imageOptions[kCGImageDestinationLossyCompressionQuality] = quality
        // The JPEG ICC describes the wide-gamut pixels even when Exif also claims sRGB.
        let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
        imageOptions[kCGImagePropertyOrientation] = properties?[kCGImagePropertyOrientation]
        imageOptions[kCGImagePropertyTIFFDictionary] = properties?[kCGImagePropertyTIFFDictionary]
        var exif = properties?[kCGImagePropertyExifDictionary] as? [CFString: Any] ?? [:]
        exif[kCGImagePropertyExifColorSpace] = 65535
        imageOptions[kCGImagePropertyExifDictionary] = exif
    }
    if !makerAppleIntegerDictionaries.isEmpty {
        let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any] ?? [:]
        var maker: [String: Any] = [:]
        if let existing = properties[kCGImagePropertyMakerAppleDictionary] as? NSDictionary {
            for (key, value) in existing {
                maker[String(describing: key)] = value
            }
        }
        for (tag, fields) in makerAppleIntegerDictionaries {
            var merged: [String: Any] = [:]
            if let existing = maker[tag] as? NSDictionary {
                for (key, value) in existing {
                    merged[String(describing: key)] = value
                }
            }
            for (key, value) in fields {
                merged[key] = NSNumber(value: value)
            }
            maker[tag] = merged
        }
        imageOptions[kCGImagePropertyMakerAppleDictionary] = maker
    }
    CGImageDestinationAddImageFromSource(destination, source, 0, imageOptions as CFDictionary)

    for payload in payloads {
        let data = try Data(contentsOf: URL(fileURLWithPath: payload.dataPath), options: [.mappedIfSafe])
        var description: [CFString: Any] = [
            kCGImagePropertyWidth: NSNumber(value: payload.width),
            kCGImagePropertyHeight: NSNumber(value: payload.height),
            kCGImagePropertyBytesPerRow: NSNumber(value: payload.bytesPerRow),
            kCGImagePropertyPixelFormat: NSNumber(value: payload.pixelFormat),
        ]
        if let orientation = payload.orientation {
            description[kCGImagePropertyOrientation] = NSNumber(value: orientation)
        }
        let auxiliary: [CFString: Any] = [
            kCGImageAuxiliaryDataInfoData: data as CFData,
            kCGImageAuxiliaryDataInfoDataDescription: description as CFDictionary,
            kCGImageAuxiliaryDataInfoMetadata: makeAuxiliaryMetadata(payload),
        ]
        CGImageDestinationAddAuxiliaryDataInfo(
            destination,
            auxiliaryType(for: payload.kind),
            auxiliary as CFDictionary
        )
    }

    guard CGImageDestinationFinalize(destination) else {
        fail("ImageIO cannot finalize auxiliary destination \(outputPath)", status: 1)
    }
}

private func imageIOEncodeSourceImage(
    inputPath: String,
    outputPath: String,
    lossyQuality: Double
) {
    guard lossyQuality.isFinite, (0.0...1.0).contains(lossyQuality) else {
        fail("imageio-encode-source-image requires lossy_quality from 0 through 1")
    }
    let inputURL = URL(fileURLWithPath: inputPath)
    let outputURL = URL(fileURLWithPath: outputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          let destination = CGImageDestinationCreateWithURL(
              outputURL as CFURL,
              UTType.heic.identifier as CFString,
              1,
              nil
          ) else {
        fail("ImageIO cannot create source-image destination for \(outputPath)", status: 1)
    }

    let imageOptions: [CFString: Any] = [
        kCGImageDestinationPreserveGainMap: true,
        kCGImageDestinationLossyCompressionQuality: lossyQuality,
    ]
    CGImageDestinationAddImageFromSource(destination, source, 0, imageOptions as CFDictionary)
    guard CGImageDestinationFinalize(destination) else {
        fail("ImageIO cannot finalize source-image destination \(outputPath)", status: 1)
    }
}

private func imageIOMergeMetadata(
    inputPath: String,
    metadataSourcePath: String,
    outputPath: String
) throws {
    let inputURL = URL(fileURLWithPath: inputPath)
    let metadataSourceURL = URL(fileURLWithPath: metadataSourcePath)
    let outputURL = URL(fileURLWithPath: outputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          let sourceType = CGImageSourceGetType(source),
          let destination = CGImageDestinationCreateWithURL(
              outputURL as CFURL,
              sourceType,
              1,
              nil
          ) else {
        fail("ImageIO cannot create metadata destination for \(outputPath)", status: 1)
    }

    var options: [CFString: Any] = [:]
    if let metadataSource = CGImageSourceCreateWithURL(metadataSourceURL as CFURL, nil),
       let metadata = CGImageSourceCopyMetadataAtIndex(metadataSource, 0, nil) {
        options[kCGImageDestinationMetadata] = metadata
        options[kCGImageDestinationMergeMetadata] = true
    }
    var error: Unmanaged<CFError>?
    let copied = CGImageDestinationCopyImageSource(
        destination,
        source,
        options.isEmpty ? nil : options as CFDictionary,
        &error
    )
    guard copied else {
        let detail = error.map { String(describing: $0.takeRetainedValue()) } ?? "unknown error"
        fail("ImageIO cannot merge source metadata into \(outputPath): \(detail)", status: 1)
    }
}

private func imageIOMergeXMP(
    inputPath: String,
    xmpPath: String,
    outputPath: String
) throws {
    let xmp = try Data(contentsOf: URL(fileURLWithPath: xmpPath), options: [.mappedIfSafe])
    guard let metadata = CGImageMetadataCreateFromXMPData(xmp as CFData) else {
        fail("ImageIO cannot parse XMP metadata \(xmpPath)", status: 1)
    }

    let inputURL = URL(fileURLWithPath: inputPath)
    let outputURL = URL(fileURLWithPath: outputPath)
    guard let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
          let sourceType = CGImageSourceGetType(source),
          let destination = CGImageDestinationCreateWithURL(
              outputURL as CFURL,
              sourceType,
              1,
              nil
          ) else {
        fail("ImageIO cannot create XMP destination for \(outputPath)", status: 1)
    }

    let options: [CFString: Any] = [
        kCGImageDestinationMetadata: metadata,
        kCGImageDestinationMergeMetadata: true,
    ]
    var error: Unmanaged<CFError>?
    let copied = CGImageDestinationCopyImageSource(
        destination,
        source,
        options as CFDictionary,
        &error
    )
    guard copied else {
        let detail = error.map { String(describing: $0.takeRetainedValue()) } ?? "unknown error"
        fail("ImageIO cannot merge XMP metadata into \(outputPath): \(detail)", status: 1)
    }
}

private func encodedResponse(for input: Data) throws -> Data {
    guard !input.isEmpty else {
        fail("apple adapter request is empty")
    }
    guard input.count <= maxTransportFrameBytes else {
        fail("apple adapter request exceeds transport safety limit")
    }
    let request = try JSONDecoder().decode(AdapterRequest.self, from: input)
    guard request.schemaVersion == schemaVersion else {
        fail("unsupported apple adapter schema_version \(request.schemaVersion)")
    }

    guard nativeProductHostIsSupported else {
        fail("XDRemux Apple adapter requires arm64 and macOS 27 or newer", status: 1)
    }

    if ["styles-decode-reverse", "styles-decode-deltm", "styles-encode-linear", "styles-readback", "styles-decode-matte", "styles-decode-linear-thumbnail", "live-styles-decode", "live-hlg-readback",
        "styles-raw9", "styles-learn", "styles-delta", "styles-thumbnail-codes"].contains(request.operation) {
        let object = try JSONSerialization.jsonObject(with: input) as! [String: Any]
        var nativeError: NSError?
        guard let result = XDStylesPerform(object, &nativeError) else {
            throw nativeError ?? NSError(domain: "XDStylesNative", code: 1)
        }
        var encoded = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
        encoded.append(0x0A)
        return encoded
    }

    if request.operation == "live-hlg-encode" {
        guard let input = request.inputPath, let output = request.outputPath else {
            fail("live-hlg-encode requires input_path and output_path")
        }
        try encodeLivePhotoHLG(manifestPath: input, outputPath: output)
        return Data("{\"schema_version\":2}\n".utf8)
    }

    let response: AdapterResponse
    switch request.operation {
    case "capabilities":
        // Advertise framework reachability only. Product planning remains Rust-owned.
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: ["photographic-styles", "portrait"],
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "imageio-auxiliary-facts":
        guard let inputPath = request.inputPath, !inputPath.isEmpty else {
            fail("imageio-auxiliary-facts requires input_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: imageIOAuxiliaryFacts(inputPath: inputPath),
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "imageio-gain-map-facts":
        guard let inputPath = request.inputPath, !inputPath.isEmpty else {
            fail("imageio-gain-map-facts requires input_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: imageIOGainMapFacts(inputPath: inputPath),
            imageProperties: nil,
            semanticMasks: nil
        )
    case "imageio-image-properties":
        guard let inputPath = request.inputPath, !inputPath.isEmpty else {
            fail("imageio-image-properties requires input_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: imageIOImageProperties(inputPath: inputPath),
            semanticMasks: nil
        )
    case "semantic-style-properties-facts":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty else {
            fail("semantic-style-properties-facts requires input_path and output_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            styleProperties: try semanticStylePropertiesFacts(
                inputPath: inputPath,
                readbackPath: outputPath
            )
        )
    case "observe-live-style-video":
        guard let input = request.inputPath, !input.isEmpty,
              let output = request.outputPath, !output.isEmpty else {
            fail("observe-live-style-video requires input_path and output_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion, capabilities: nil, auxiliary: nil,
            gainMap: nil, imageProperties: nil, semanticMasks: nil,
            liveStyleVideo: try observeLiveStyleVideo(
                inputPath: input,
                outputPath: output,
                matteOutputDir: request.matteOutputDir
            )
        )
    case "apply-live-style-lut":
        guard let input = request.inputPath, !input.isEmpty,
              let lut = request.metadataSourcePath, !lut.isEmpty,
              let output = request.outputPath, !output.isEmpty,
              let dimension = request.orientation else {
            fail("apply-live-style-lut requires input_path, metadata_source_path, output_path, and orientation (dimension)")
        }
        try applyLiveStyleLut(
            inputPath: input,
            lutPath: lut,
            outputPath: output,
            dimension: Int(dimension)
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "videotoolbox-encode-main10":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let configuration = request.videoToolboxMain10 else {
            fail("videotoolbox-encode-main10 requires input_path, output_path, and video_toolbox_main10")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            videoToolboxMain10: try encodeVideoToolboxMain10(
                inputPath: inputPath,
                outputPath: outputPath,
                configuration: configuration
            )
        )
    case "videotoolbox-encode-l8":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let configuration = request.videoToolboxMain10 else {
            fail("videotoolbox-encode-l8 requires input_path, output_path, and video_toolbox_main10")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            videoToolboxMain10: try encodeVideoToolboxL8(
                inputPath: inputPath,
                outputPath: outputPath,
                configuration: configuration
            )
        )
    case "texture-prepare", "texture-infer", "texture-statistics", "texture-readback":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty else {
            fail("Texture primitive requires input_path and output_path")
        }
        try runTexturePrimitive(
            operation: request.operation,
            input: inputPath,
            output: outputPath,
            configuration: request.texture
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion, capabilities: nil, auxiliary: nil,
            gainMap: nil, imageProperties: nil, semanticMasks: nil
        )
    case "cinematic-envelope":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let configuration = request.cinematicEnvelope else {
            fail("cinematic-envelope requires input_path, output_path, and cinematic_envelope")
        }
        var frameCount: UInt64 = 0
        var errorBytes = [CChar](repeating: 0, count: 4096)
        let status = inputPath.withCString { inputCString in
            outputPath.withCString { outputCString in
                errorBytes.withUnsafeMutableBufferPointer { errorBuffer in
                    withUnsafeMutablePointer(to: &frameCount) { frameCountPointer in
                        xdremux_cinematic_generate(
                            inputCString,
                            outputCString,
                            configuration.focalLength35mm,
                            configuration.aperture,
                            frameCountPointer,
                            errorBuffer.baseAddress,
                            errorBuffer.count
                        )
                    }
                }
            }
        }
        guard status == 0 else {
            let detail = errorBytes.withUnsafeBufferPointer { bytes in
                bytes.baseAddress.map { String(cString: $0) } ?? "unknown native failure"
            }
            fail("Cinematic envelope failed (status \(status)): \(detail)", status: status)
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            cinematicEnvelope: CinematicEnvelopeFacts(
                outputPath: outputPath,
                processedFrames: Int(frameCount),
                focalLength35mm: configuration.focalLength35mm,
                aperture: configuration.aperture,
                disparityTrackWritten: false,
                generatedByAppleProviderAndRefiner: true
            )
        )
    case "vision-semantic-mattes":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let roles = request.roles, !roles.isEmpty else {
            fail("vision-semantic-mattes requires input_path, output_path, and roles")
        }
        let carrierWork = DispatchGroup()
        if let carrierPath = request.portraitCarrierPath {
            guard !carrierPath.isEmpty, let quality = request.lossyQuality else {
                fail("portrait_carrier_path requires an output path and lossy_quality")
            }
            // The source JPEG is immutable. ImageIO creates its own source
            // and destination while Vision reads the same photo.
            DispatchQueue.global(qos: .userInitiated).async(group: carrierWork) {
                autoreleasepool {
                    imageIOEncodeSourceImage(
                        inputPath: inputPath,
                        outputPath: carrierPath,
                        lossyQuality: quality
                    )
                }
            }
        }
        defer { carrierWork.wait() }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: try generateVisionSemanticMattes(
                inputPath: inputPath,
                outputPath: outputPath,
                roles: roles,
                orientationOverride: request.orientation
            )
        )
    case "vision-scene-classification":
        guard let inputPath = request.inputPath, !inputPath.isEmpty else {
            fail("vision-scene-classification requires input_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            sceneClassification: try classifyVisionScene(inputPath: inputPath)
        )
    case "coreimage-render-l8":
        guard let outputPath = request.outputPath, !outputPath.isEmpty,
              let configuration = request.renderL8 else {
            fail("coreimage-render-l8 requires output_path and render_l8")
        }
        try renderL8(
            maskPath: configuration.maskPath,
            outputPath: outputPath,
            sourceWidth: Int(configuration.sourceWidth),
            sourceHeight: Int(configuration.sourceHeight),
            targetWidth: Int(configuration.targetWidth),
            targetHeight: Int(configuration.targetHeight),
            orientationRaw: configuration.orientation
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "coreimage-edge-preserve-upsample-l8":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let configuration = request.edgePreserveUpsample else {
            fail(
                "coreimage-edge-preserve-upsample-l8 requires input_path, output_path, and edge_preserve_upsample"
            )
        }
        try edgePreserveUpsampleL8(
            guidePath: inputPath,
            smallMaskPath: configuration.smallMaskPath,
            outputPath: outputPath,
            smallWidth: Int(configuration.smallWidth),
            smallHeight: Int(configuration.smallHeight),
            targetWidth: Int(configuration.targetWidth),
            targetHeight: Int(configuration.targetHeight),
            spatialSigma: configuration.spatialSigma,
            lumaSigma: configuration.lumaSigma
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "imageio-write-auxiliary":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let payloads = request.auxiliaryPayloads, !payloads.isEmpty else {
            fail("imageio-write-auxiliary requires input_path, output_path, and auxiliary_payloads")
        }
        try imageIOWriteAuxiliary(
            inputPath: inputPath,
            outputPath: outputPath,
            payloads: payloads,
            makerAppleIntegerDictionaries: request.makerAppleIntegerDictionaries ?? [:],
            heicQuality: request.lossyQuality
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "imageio-encode-source-image":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let lossyQuality = request.lossyQuality else {
            fail("imageio-encode-source-image requires input_path, output_path, and lossy_quality")
        }
        imageIOEncodeSourceImage(
            inputPath: inputPath,
            outputPath: outputPath,
            lossyQuality: lossyQuality
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "imageio-merge-metadata":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let metadataSourcePath = request.metadataSourcePath, !metadataSourcePath.isEmpty else {
            fail("imageio-merge-metadata requires input_path, output_path, and metadata_source_path")
        }
        try imageIOMergeMetadata(
            inputPath: inputPath,
            metadataSourcePath: metadataSourcePath,
            outputPath: outputPath
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    case "coreimage-write-heif-hdr":
        guard let outputPath = request.outputPath, !outputPath.isEmpty,
              let configuration = request.systemHeifHdr,
              let sdrPath = configuration.sdrPath, !sdrPath.isEmpty,
              let hdrPath = configuration.hdrPath, !hdrPath.isEmpty,
              let width = configuration.width, width > 0,
              let height = configuration.height, height > 0,
              let contentHeadroom = configuration.contentHeadroom,
              let gainMapAsRgb = configuration.gainMapAsRgb else {
            fail("coreimage-write-heif-hdr requires output_path and a complete system_heif_hdr payload")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            systemHeifHdr: try writeSystemHeifHdr(
                outputPath: outputPath,
                sdrPath: sdrPath,
                hdrPath: hdrPath,
                readbackPath: configuration.readbackPath,
                width: Int(width),
                height: Int(height),
                contentHeadroom: contentHeadroom,
                gainMapAsRgb: gainMapAsRgb
            )
        )
    case "imageio-read-legacy-gain-map":
        guard let inputPath = request.inputPath, !inputPath.isEmpty else {
            fail("imageio-read-legacy-gain-map requires input_path")
        }
        let facts = try readLegacyAppleGainMap(inputPath: inputPath)
        var encoded = try JSONSerialization.data(withJSONObject: [
            "schema_version": schemaVersion,
            "width": facts.width, "height": facts.height,
            "byte_count": facts.bytes, "headroom": facts.headroom,
        ])
        encoded.append(0x0A)
        return encoded
    case "imageio-read-system-hdr":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let configuration = request.systemHeifHdr else {
            fail("imageio-read-system-hdr requires input_path and system_heif_hdr.readback_path")
        }
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil,
            systemHeifHdr: try readSystemHeifHdr(
                inputPath: inputPath,
                readbackPath: configuration.readbackPath,
                contentHeadroomSent: nil,
                gainMapAsRgb: nil
            )
        )
    case "imageio-merge-xmp":
        guard let inputPath = request.inputPath, !inputPath.isEmpty,
              let outputPath = request.outputPath, !outputPath.isEmpty,
              let xmpPath = request.primaryMetadataXMPPath, !xmpPath.isEmpty else {
            fail("imageio-merge-xmp requires input_path, output_path, and primary_metadata_xmp_path")
        }
        try imageIOMergeXMP(
            inputPath: inputPath,
            xmpPath: xmpPath,
            outputPath: outputPath
        )
        response = AdapterResponse(
            schemaVersion: schemaVersion,
            capabilities: nil,
            auxiliary: nil,
            gainMap: nil,
            imageProperties: nil,
            semanticMasks: nil
        )
    default:
        fail("unsupported apple adapter operation \(request.operation)")
    }

    var encoded = try JSONEncoder().encode(response)
    encoded.append(0x0A)
    return encoded
}

private func runOneShotTransport() throws {
    let input = FileHandle.standardInput.readDataToEndOfFile()
    try FileHandle.standardOutput.write(contentsOf: encodedResponse(for: input))
}

private func readPersistentTransportChunk() throws -> Data? {
    var buffer = [UInt8](repeating: 0, count: transportReadChunkBytes)
    while true {
        let count = buffer.withUnsafeMutableBytes { bytes in
            Darwin.read(STDIN_FILENO, bytes.baseAddress, bytes.count)
        }
        if count > 0 {
            return Data(buffer.prefix(count))
        }
        if count == 0 {
            return nil
        }
        if errno == EINTR {
            continue
        }
        throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
    }
}

private func runPersistentTransport() throws {
    let output = FileHandle.standardOutput
    var pending = Data()

    while let chunk = try readPersistentTransportChunk() {
        pending.append(chunk)
        while let newline = pending.firstIndex(of: 0x0A) {
            let frameLength = pending.distance(from: pending.startIndex, to: newline)
            guard frameLength <= maxTransportFrameBytes else {
                fail("apple adapter request exceeds transport safety limit")
            }
            var frame = Data(pending[..<newline])
            pending.removeFirst(frameLength + 1)
            if frame.last == 0x0D {
                frame.removeLast()
            }
            guard !frame.isEmpty else {
                fail("apple adapter persistent request frame is empty")
            }
            try output.write(contentsOf: encodedResponse(for: frame))
        }
        guard pending.count <= maxTransportFrameBytes else {
            fail("apple adapter request exceeds transport safety limit")
        }
    }

    guard pending.isEmpty else {
        fail("apple adapter persistent request ended without a newline")
    }
}

let transportArguments = Array(CommandLine.arguments.dropFirst())
do {
    if transportArguments.isEmpty {
        try runOneShotTransport()
    } else if transportArguments == [persistentTransportArgument] {
        try runPersistentTransport()
    } else {
        fail("unsupported apple adapter transport arguments")
    }
} catch {
    fail("invalid apple adapter request: \(error)")
}
