#import <AVFoundation/AVFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <zlib.h>

// These are Photos editor interfaces. Only the integration test loads them.
@interface NSObject (LiveStyleHeadless)
+ (void)configureNeutrinoCacheDirectoryIfNeeded;
+ (id)livePhotoSourceWithPhotoURL:(NSURL *)photo videoComplementURL:(NSURL *)movie;
+ (id)importPropertiesWithEXIFOrientation:(NSInteger)orientation;
+ (NSArray *)requiredVideoCompositionOutputTracksForAsset:(AVAsset *)asset;
+ (BOOL)canRenderStylesOnComposition:(id)composition;
+ (BOOL)canRenderTextureStylesOnComposition:(id)composition;
- (id)initWithEditSource:(id)source;
- (id)loadPhotoEditData:(NSData *)data formatIdentifier:(NSString *)identifier formatVersion:(NSString *)version
       importProperties:(id)properties error:(NSError **)error;
- (id)composition;
- (void)setSource:(id)source mediaType:(NSInteger)mediaType;
- (void)setCompositionController:(id)controller;
- (void)renderVideoWithTargetSize:(CGSize)size contentMode:(NSInteger)mode name:(NSString *)name
        completion:(void (^)(AVAsset *, AVVideoComposition *, AVAudioMix *, NSError *))completion;
- (void)renderImageWithTargetSize:(CGSize)size contentMode:(NSInteger)mode name:(NSString *)name
        completion:(void (^)(CGImageRef, NSDictionary *, NSError *))completion;
- (id)exportVideoToURL:(NSURL *)url preset:(NSString *)preset livePhotoPairingIdentifier:(NSString *)pair
           completion:(void (^)(BOOL, CGSize, NSError *))completion;
@end

// Candidate-slice observer for NUVideoUtilities +indexesOfSemanticStyleVideoSampleSlices:
static NSMutableArray<NSDictionary *> *gSemanticCandidateWindows = nil;
static IMP gOriginalIndexesOfSemanticStyleIMP = NULL;

static id ObservedIndexesOfSemanticStyle(id self, SEL _cmd, id slices) {
    typedef id (*OrigFn)(id, SEL, id);
    id result = ((OrigFn)gOriginalIndexesOfSemanticStyleIMP)(self, _cmd, slices);
    @synchronized (gSemanticCandidateWindows) {
        NSUInteger total = [slices respondsToSelector:@selector(count)] ? [(NSArray *)slices count] : 0;
        NSUInteger selected = [result isKindOfClass:[NSIndexSet class]] ? [(NSIndexSet *)result count] : 0;
        [gSemanticCandidateWindows addObject:@{@"total": @(total), @"selected": @(selected)}];
    }
    return result;
}

static BOOL InstallSemanticCandidateObserver(void) {
    Class cls = NSClassFromString(@"NUVideoUtilities");
    if (!cls) return NO;
    SEL sel = NSSelectorFromString(@"indexesOfSemanticStyleVideoSampleSlices:");
    Method m = class_getClassMethod(cls, sel);
    if (!m) return NO;
    gSemanticCandidateWindows = [NSMutableArray array];
    gOriginalIndexesOfSemanticStyleIMP = method_setImplementation(m, (IMP)ObservedIndexesOfSemanticStyle);
    return gOriginalIndexesOfSemanticStyleIMP != NULL;
}

static NSDictionary *CandidateWindowSummary(BOOL hooked) {
    if (!hooked || !gSemanticCandidateWindows) {
        return @{@"hooked": @NO, @"windows": @0, @"windowsWithCandidates": @0,
                 @"minSelected": @0, @"medianSelected": @0, @"maxSelected": @0};
    }
    NSArray<NSDictionary *> *copy = nil;
    @synchronized (gSemanticCandidateWindows) {
        copy = [gSemanticCandidateWindows copy];
    }
    NSUInteger count = copy.count;
    if (count == 0) {
        return @{@"hooked": @YES, @"windows": @0, @"windowsWithCandidates": @0,
                 @"minSelected": @0, @"medianSelected": @0, @"maxSelected": @0};
    }
    NSMutableArray<NSNumber *> *selected = [NSMutableArray arrayWithCapacity:count];
    NSUInteger withCandidates = 0;
    for (NSDictionary *entry in copy) {
        NSNumber *s = entry[@"selected"];
        [selected addObject:s];
        if (s.unsignedIntegerValue > 0) withCandidates += 1;
    }
    [selected sortUsingSelector:@selector(compare:)];
    return @{
        @"hooked": @YES,
        @"windows": @(count),
        @"windowsWithCandidates": @(withCandidates),
        @"minSelected": selected.firstObject,
        @"medianSelected": selected[count / 2],
        @"maxSelected": selected.lastObject,
        @"firstWindows": [copy subarrayWithRange:NSMakeRange(0, MIN((NSUInteger)8, count))],
    };
}

static NSData *Deflate(NSData *input) {
    if (!input) return nil;
    z_stream stream = {0};
    if (deflateInit2(&stream, 1, Z_DEFLATED, -MAX_WBITS, 8, Z_DEFAULT_STRATEGY) != Z_OK) return nil;
    NSMutableData *output = [NSMutableData dataWithLength:compressBound(input.length)];
    stream.next_in = (Bytef *)input.bytes;
    stream.avail_in = (uInt)input.length;
    stream.next_out = output.mutableBytes;
    stream.avail_out = (uInt)output.length;
    int status = deflate(&stream, Z_FINISH);
    output.length = stream.total_out;
    deflateEnd(&stream);
    return status == Z_STREAM_END ? output : nil;
}

static NSDictionary *Adjustment(NSString *identifier, NSDictionary *settings, BOOL enabled) {
    return @{@"identifier": identifier, @"settings": settings, @"enabled": @(enabled),
             @"formatVersion": @1, @"formatIdentifier": @"com.apple.photo"};
}

static id Renderer(NSURL *photo, NSURL *video, double tone, double color, double intensity,
                   NSString *cast, BOOL enabled, NSString *texture, double grain, NSError **error) {
    CGImageSourceRef image = CGImageSourceCreateWithURL((__bridge CFURLRef)photo, NULL);
    if (!image) return nil;
    NSDictionary *properties = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(image, 0, NULL));
    CFRelease(image);
    NSNumber *orientation = properties[(NSString *)kCGImagePropertyOrientation] ?: @1;
    NSNumber *width = properties[(NSString *)kCGImagePropertyPixelWidth];
    NSNumber *height = properties[(NSString *)kCGImagePropertyPixelHeight];
    if (!width || !height) return nil;
    NSMutableArray *adjustments = [NSMutableArray arrayWithObject:Adjustment(@"SemanticStyle", @{
        @"version": @1, @"tone": @(tone), @"color": @(color), @"enabled": @(enabled),
        @"cast": cast ?: @"Standard", @"intensity": @(intensity)
    }, enabled)];
    if (texture && ![texture isEqualToString:@"-"]) {
        [adjustments addObject:Adjustment(@"TextureStyle", @{
            @"version": @1, @"preset": texture, @"enabled": @YES, @"intensity": @1, @"grainIntensity": @(grain)
        }, YES)];
    }
    NSDictionary *document = @{
        @"metadata": @{@"orientation": orientation, @"masterWidth": width, @"masterHeight": height},
        @"formatVersion": @1,
        @"versionInfo": @{@"appVersion": @"XDRemux", @"schemaRevision": @0, @"platform": @"macOS"},
        @"adjustments": adjustments
    };
    NSData *recipe = Deflate([NSJSONSerialization dataWithJSONObject:document options:0 error:error]);
    if (!recipe) return nil;
    id source = [NSClassFromString(@"PLLivePhotoEditSource") livePhotoSourceWithPhotoURL:photo videoComplementURL:video];
    id imports = [NSClassFromString(@"PLPhotoEditImportProperties") importPropertiesWithEXIFOrientation:orientation.integerValue];
    id controller = [[NSClassFromString(@"PLPhotoEditPersistenceManager") new] loadPhotoEditData:recipe
        formatIdentifier:@"com.apple.photo" formatVersion:@"1.12" importProperties:imports error:error];
    if (!source || !controller) return nil;
    [controller setSource:[source valueForKey:@"source"] mediaType:3]; // Live Photo.
    Class cls = NSClassFromString(@"PLPhotoEditRenderer");
    [cls configureNeutrinoCacheDirectoryIfNeeded];
    id renderer = [[cls alloc] initWithEditSource:source];
    [renderer setCompositionController:controller];
    return renderer;
}

static int ProbeStyleCapability(void) {
    NSDictionary *document = @{
        @"metadata": @{@"orientation": @1, @"masterWidth": @1024, @"masterHeight": @1024},
        @"formatVersion": @1,
        @"versionInfo": @{@"appVersion": @"XDRemux", @"schemaRevision": @0, @"platform": @"macOS"},
        @"adjustments": @[Adjustment(@"SemanticStyle", @{
            @"version": @1, @"tone": @0, @"color": @0, @"enabled": @YES,
            @"cast": @"Standard", @"intensity": @1
        }, YES)]
    };
    NSData *recipe = Deflate([NSJSONSerialization dataWithJSONObject:document options:0 error:nil]);
    if (!recipe) {
        fprintf(stderr, "Failed to encode SemanticStyle capability recipe\n");
        return 3;
    }
    NSError *error = nil;
    id imports = [NSClassFromString(@"PLPhotoEditImportProperties") importPropertiesWithEXIFOrientation:1];
    id controller = [[NSClassFromString(@"PLPhotoEditPersistenceManager") new] loadPhotoEditData:recipe
        formatIdentifier:@"com.apple.photo" formatVersion:@"1.12" importProperties:imports error:&error];
    NSDictionary *result = nil;
    if (controller != nil) {
        result = @{@"semanticStyleSupported": @YES};
    } else {
        NSString *desc = [NSString stringWithFormat:@"%@ (%@)", error.description ?: @"", error.localizedDescription ?: @""];
        // The probe recipe contains only the SemanticStyle adjustment with verified
        // settings. NUError domain code 9 is Neutrino's "Unsupported" error class;
        // schema/syntax errors are reported under different NUError codes (e.g. 3).
        BOOL unsupportedSemanticStyle =
            [error.domain isEqualToString:@"NUError"] && error.code == 9;
        if (!unsupportedSemanticStyle) {
            fprintf(stderr, "SemanticStyle capability probe failed unexpectedly: %s (domain=%s code=%ld)\n",
                    desc.UTF8String, (error.domain ?: @"nil").UTF8String, (long)error.code);
            return 3;
        }
        result = @{
            @"semanticStyleSupported": @NO,
            @"errorDomain": error.domain ?: @"",
            @"errorCode": @(error.code),
            @"reason": desc
        };
    }
    NSData *json = [NSJSONSerialization dataWithJSONObject:result options:0 error:nil];
    fwrite(json.bytes, 1, json.length, stdout);
    fputc('\n', stdout);
    fflush(stdout);
    return 0;
}

static BOOL Wait(dispatch_semaphore_t done, NSTimeInterval seconds) {
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:seconds];
    while (dispatch_semaphore_wait(done, DISPATCH_TIME_NOW) != 0) {
        if (deadline.timeIntervalSinceNow <= 0) return NO;
        [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode
                                beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
    }
    return YES;
}

static NSArray *Grid(CVPixelBufferRef buffer, size_t plane, size_t channels) {
    const size_t edge = 16;
    NSMutableArray *result = [NSMutableArray arrayWithCapacity:edge * edge * channels];
    const uint8_t *base = CVPixelBufferGetBaseAddressOfPlane(buffer, plane);
    size_t height = CVPixelBufferGetHeightOfPlane(buffer, plane);
    size_t width = CVPixelBufferGetWidthOfPlane(buffer, plane);
    size_t stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
    for (size_t y = 0; y < edge; ++y) {
        const uint16_t *row = (const uint16_t *)(base + stride * ((2 * y + 1) * height / (2 * edge)));
        for (size_t x = 0; x < edge; ++x) {
            size_t index = channels * ((2 * x + 1) * width / (2 * edge));
            for (size_t c = 0; c < channels; ++c) [result addObject:@(row[index + c] >> 6)];
        }
    }
    return result;
}

static NSArray<NSDictionary *> *DescribeAuxiliaryTracks(AVAsset *asset) {
    NSMutableArray<NSDictionary *> *tracks = [NSMutableArray array];
    for (AVAssetTrack *track in [asset tracksWithMediaType:AVMediaTypeAuxiliaryPicture]) {
        NSMutableArray<NSString *> *tags = [NSMutableArray array];
        for (AVMetadataItem *item in track.metadata) {
            id val = item.value;
            if ([val isKindOfClass:[NSString class]]) {
                [tags addObject:(NSString *)val];
            } else if ([val isKindOfClass:[NSData class]]) {
                NSString *s = [[NSString alloc] initWithData:(NSData *)val encoding:NSUTF8StringEncoding];
                if (s.length) [tags addObject:s];
            }
        }
        NSDictionary *ext = @{};
        CMVideoDimensions dims = {0, 0};
        if (track.formatDescriptions.count > 0) {
            CMFormatDescriptionRef desc = (__bridge CMFormatDescriptionRef)track.formatDescriptions.firstObject;
            dims = CMVideoFormatDescriptionGetDimensions(desc);
            NSDictionary *raw = (__bridge NSDictionary *)CMFormatDescriptionGetExtensions(desc);
            if (raw) ext = raw;
        }
        [tracks addObject:@{
            @"trackID": @(track.trackID),
            @"width": @(dims.width),
            @"height": @(dims.height),
            @"tags": tags,
            @"primaries": ext[@"CVImageBufferColorPrimaries"] ?: @"",
            @"transfer": ext[@"CVImageBufferTransferFunction"] ?: @"",
            @"matrix": ext[@"CVImageBufferYCbCrMatrix"] ?: @"",
            @"logTransfer": ext[@"LogTransferFunction"] ?: @"",
        }];
    }
    return tracks;
}

static NSDictionary *Frame(CMSampleBufferRef sample, NSUInteger index, BOOL fullGrid) {
    CVPixelBufferRef buffer = CMSampleBufferGetImageBuffer(sample);
    if (!buffer || CVPixelBufferGetPixelFormatType(buffer) != kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
        CVPixelBufferLockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return nil;
    size_t width = CVPixelBufferGetWidthOfPlane(buffer, 0);
    size_t height = CVPixelBufferGetHeightOfPlane(buffer, 0);
    size_t stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0);
    const uint8_t *plane = CVPixelBufferGetBaseAddressOfPlane(buffer, 0);
    uint64_t shadow = 0, highlights = 0, lumaSum = 0;
    uint32_t hist[1024] = {0};
    unsigned maxCode = 0;
    for (size_t y = 0; y < height; ++y) {
        const uint16_t *row = (const uint16_t *)(plane + y * stride);
        for (size_t x = 0; x < width; ++x) {
            unsigned code = row[x] >> 6;
            if (code > maxCode) maxCode = code;
            if (code < 1024) hist[code] += 1;
            lumaSum += code;
            // 75% of the nominal ten-bit video code range.
            highlights += code > 721;
            if (x >= width / 16 && x < width / 4 && y >= height / 3 && y < height / 2) shadow += code;
        }
    }
    uint64_t totalPixels = (uint64_t)width * (uint64_t)height;
    uint64_t p50Target = totalPixels / 2;
    uint64_t p99Target = (totalPixels * 99) / 100;
    uint64_t acc = 0;
    unsigned p50 = 0, p99 = 0;
    BOOL gotP50 = NO, gotP99 = NO;
    for (unsigned c = 0; c < 1024; ++c) {
        acc += hist[c];
        if (!gotP50 && acc >= p50Target) { p50 = c; gotP50 = YES; }
        if (!gotP99 && acc >= p99Target) { p99 = c; gotP99 = YES; break; }
    }
    double shadowMean = (double)shadow / ((width / 4 - width / 16) * (height / 2 - height / 3));
    double lumaMean = (double)lumaSum / (double)totalPixels;
    CMTime stamp = CMSampleBufferGetPresentationTimeStamp(sample);
    NSString *transfer = CFBridgingRelease(CVBufferCopyAttachment(buffer, kCVImageBufferTransferFunctionKey, NULL));
    NSString *primaries = CFBridgingRelease(CVBufferCopyAttachment(buffer, kCVImageBufferColorPrimariesKey, NULL));
    NSMutableDictionary *result = [@{
        @"pts": @[@(stamp.value), @(stamp.timescale)], @"shadow": @(shadowMean), @"max": @(maxCode),
        @"lumaMean": @(lumaMean), @"lumaP50": @(p50), @"lumaP99": @(p99),
        @"above721": @((double)highlights / (width * height)),
        @"transfer": transfer ?: @"", @"primaries": primaries ?: @""
    } mutableCopy];
    if (fullGrid || index % 7 == 0) {
        result[@"y"] = Grid(buffer, 0, 1);
        result[@"uv"] = Grid(buffer, 1, 2);
    }
    CVPixelBufferUnlockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly);
    return result;
}

static NSDictionary *StillSummary(id renderer) {
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block CGImageRef rendered = NULL;
    [renderer renderImageWithTargetSize:CGSizeMake(256, 256) contentMode:0 name:@"XDRemux Still Check"
                             completion:^(CGImageRef img, NSDictionary *info, NSError *error) {
        if (img) rendered = CGImageRetain(img);
        dispatch_semaphore_signal(done);
    }];
    if (!Wait(done, 30) || !rendered) return @{@"available": @NO};
    size_t w = CGImageGetWidth(rendered), h = CGImageGetHeight(rendered);
    NSMutableData *rgba = [NSMutableData dataWithLength:w * h * 4];
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceDisplayP3);
    CGContextRef ctx = CGBitmapContextCreate(rgba.mutableBytes, w, h, 8, w * 4, cs,
                                             kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    if (ctx) {
        CGContextDrawImage(ctx, CGRectMake(0, 0, w, h), rendered);
        CGContextRelease(ctx);
    }
    CGColorSpaceRelease(cs);
    CGImageRelease(rendered);
    const uint8_t *px = rgba.bytes;
    double sum = 0;
    for (size_t i = 0; i < w * h; ++i) {
        double r = px[i * 4] / 255.0, g = px[i * 4 + 1] / 255.0, b = px[i * 4 + 2] / 255.0;
        sum += 0.22897 * r + 0.69174 * g + 0.07929 * b;
    }
    return @{@"available": @YES, @"width": @(w), @"height": @(h),
             @"lumaMean": @(sum / (double)(w * h))};
}

static int Export(id renderer, NSURL *destination) {
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block BOOL finished = NO;
    [renderer exportVideoToURL:destination preset:AVAssetExportPresetHEVCHighestQuality
          livePhotoPairingIdentifier:NSUUID.UUID.UUIDString completion:^(BOOL ok, CGSize size, NSError *error) {
        finished = ok;
        if (error) fprintf(stderr, "Export failed: %s\n", error.description.UTF8String);
        dispatch_semaphore_signal(done);
    }];
    return Wait(done, 120) && finished ? 0 : 4;
}

// Read the saved controls from the original MOV, independently of the edits
// requested from the preview renderer.
static NSDictionary *MovieStyleControls(NSURL *movie) {
    AVURLAsset *asset = [AVURLAsset URLAssetWithURL:movie options:nil];
    NSMutableDictionary *controls = [NSMutableDictionary dictionary];
    NSString *prefix = @"com.apple.quicktime.smartstyle.";
    for (AVMetadataItem *item in [asset metadataForFormat:AVMetadataFormatQuickTimeMetadata]) {
        if (![item.key isKindOfClass:NSString.class]) continue;
        NSString *key = (NSString *)item.key;
        if ([key hasPrefix:prefix] && item.numberValue) {
            controls[[key substringFromIndex:prefix.length]] = item.numberValue;
        }
    }
    return controls;
}

static int Preview(id renderer, NSURL *movie, BOOL fullGrid, BOOL withStill) {
    BOOL hooked = InstallSemanticCandidateObserver();
    id native = [renderer composition];
    BOOL photographic = [NSClassFromString(@"PISemanticStyleAutoCalculator") canRenderStylesOnComposition:native];
    BOOL texture = [NSClassFromString(@"PITextureStyleAutoCalculator") canRenderTextureStylesOnComposition:native];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block AVAsset *asset;
    __block AVVideoComposition *composition;
    [renderer renderVideoWithTargetSize:CGSizeMake(512, 512) contentMode:0 name:@"XDRemux Live Styles test"
                             completion:^(AVAsset *a, AVVideoComposition *c, AVAudioMix *mix, NSError *error) {
        asset = a;
        composition = c;
        if (error) fprintf(stderr, "Preview failed: %s\n", error.description.UTF8String);
        dispatch_semaphore_signal(done);
    }];
    if (!Wait(done, 30) || !asset || !composition) return 5;
    NSError *error = nil;
    AVAssetReader *reader = [AVAssetReader assetReaderWithAsset:asset error:&error];
    NSArray *tracks = [NSClassFromString(@"NUVideoUtilities") requiredVideoCompositionOutputTracksForAsset:asset];
    if (!reader || !tracks.count) return 6;
    AVAssetReaderVideoCompositionOutput *output = [AVAssetReaderVideoCompositionOutput
        assetReaderVideoCompositionOutputWithVideoTracks:tracks
        videoSettings:@{(NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange)}];
    output.videoComposition = composition;
    if (![reader canAddOutput:output]) return 6;
    [reader addOutput:output];
    if (![reader startReading]) {
        fprintf(stderr, "Reader failed: %s\n", reader.error.description.UTF8String);
        return 6;
    }
    NSMutableArray *frames = [NSMutableArray array];
    for (;;) @autoreleasepool {
        CMSampleBufferRef sample = [output copyNextSampleBuffer];
        if (!sample) break;
        NSDictionary *frame = Frame(sample, frames.count, fullGrid);
        CFRelease(sample);
        if (!frame) return 7;
        [frames addObject:frame];
    }
    if (reader.status != AVAssetReaderStatusCompleted || frames.count == 0) return 8;
    NSMutableDictionary *manifest = [@{
        @"photographicStyles": @(photographic), @"textureStyles": @(texture), @"frames": frames,
        @"compositor": NSStringFromClass(composition.customVideoCompositorClass) ?: @"",
        @"auxiliaryTracks": DescribeAuxiliaryTracks(asset),
        @"movieStyleControls": MovieStyleControls(movie),
        @"semanticStyleCandidates": CandidateWindowSummary(hooked),
    } mutableCopy];
    if (withStill) {
        manifest[@"still"] = StillSummary(renderer);
    }
    NSData *json = [NSJSONSerialization dataWithJSONObject:manifest options:0 error:&error];
    if (!json) return 9;
    fwrite(json.bytes, 1, json.length, stdout);
    puts("");
    return 0;
}

static int ProbeRuntimeTags(void) {
    NSMutableDictionary *out = [NSMutableDictionary dictionary];
    NSArray<NSString *> *classes = @[
        @"NUVideoUtilities", @"PISemanticStyleLearnNode", @"PISemanticStyleVideoFrameCacheNode",
        @"PISemanticStyleAutoCalculator", @"AVAssetTrack"
    ];
    for (NSString *name in classes) {
        Class cls = NSClassFromString(name);
        if (!cls) continue;
        NSMutableArray *methods = [NSMutableArray array];
        for (int meta = 0; meta < 2; ++meta) {
            unsigned int count = 0;
            Method *list = class_copyMethodList(meta ? object_getClass(cls) : cls, &count);
            for (unsigned int i = 0; i < count; ++i) {
                NSString *sel = NSStringFromSelector(method_getName(list[i]));
                NSString *lower = sel.lowercaseString;
                if ([lower containsString:@"style"] || [lower containsString:@"matte"] ||
                    [lower containsString:@"aux"] || [lower containsString:@"slice"] ||
                    [lower containsString:@"video"] || [lower containsString:@"delta"] ||
                    [lower containsString:@"thumbnail"] || [lower containsString:@"tag"] ||
                    [lower containsString:@"semantic"]) {
                    [methods addObject:[NSString stringWithFormat:@"%s%@", meta ? "+" : "-", sel]];
                }
            }
            free(list);
        }
        [methods sortUsingSelector:@selector(compare:)];
        out[name] = methods;
    }
    // Probe known QuickTime / CoreMedia video-map constants via dlsym or NUVideoUtilities.
    NSMutableDictionary *auxMap = [NSMutableDictionary dictionary];
    Class nuClass = NSClassFromString(@"NUVideoUtilities");
    SEL tagSel = NSSelectorFromString(@"auxiliaryTrackInAsset:ofType:error:");
    auxMap[@"hasAuxiliaryTrackInAssetOfType"] = @(nuClass && [nuClass respondsToSelector:tagSel]);
    // Also probe AVTrackAssociationType / CMMetadata identifiers if present in NeutrinoCore.
    NSArray<NSString *> *symNames = @[
        @"AVTrackAssociationTypeVideoMap",
        @"kCMMetadataIdentifier_QuickTimeMetadataVideoMap",
        @"kCMTagCollectionTag_VideoMap",
        @"NUAuxiliaryImageTypeToString",
        @"NUAuxiliaryImageTypeFromString",
    ];
    for (NSString *sym in symNames) {
        void *ptr = dlsym(RTLD_DEFAULT, sym.UTF8String);
        auxMap[sym] = @(ptr != NULL);
    }
    // Check NUVideoUtilities helper selectors that return strings/tags directly (0-arg class methods).
    if (nuClass) {
        unsigned int count = 0;
        Method *list = class_copyMethodList(object_getClass(nuClass), &count);
        NSMutableDictionary *zeroArgValues = [NSMutableDictionary dictionary];
        for (unsigned int i = 0; i < count; ++i) {
            SEL s = method_getName(list[i]);
            NSString *selName = NSStringFromSelector(s);
            NSString *lower = selName.lowercaseString;
            if (![selName containsString:@":"] &&
                ([lower containsString:@"matte"] || [lower containsString:@"aux"] ||
                 [lower containsString:@"style"] || [lower containsString:@"tag"] ||
                 [lower containsString:@"key"] || [lower containsString:@"identifier"])) {
                char retType[32] = {0};
                method_getReturnType(list[i], retType, sizeof(retType));
                if (retType[0] == '@') {
                    id val = ((id (*)(id, SEL))objc_msgSend)(nuClass, s);
                    if (val) zeroArgValues[selName] = [val description];
                }
            }
        }
        free(list);
        auxMap[@"zeroArgTagValues"] = zeroArgValues;
        // Also probe NUAuxiliaryImageTypeToString(1..16) and known auxiliary tag selectors.
        typedef NSString *(*AuxTypeStrFn)(NSInteger);
        AuxTypeStrFn typeToStr = (AuxTypeStrFn)dlsym(RTLD_DEFAULT, "NUAuxiliaryImageTypeToString");
        if (typeToStr) {
            NSMutableDictionary *types = [NSMutableDictionary dictionary];
            for (NSInteger t = 0; t <= 16; ++t) {
                NSString *s = typeToStr(t);
                if (s.length) types[@(t).stringValue] = s;
            }
            auxMap[@"NUAuxiliaryImageTypeToString"] = types;
        }
        SEL auxMetaTagSel = NSSelectorFromString(@"auxiliaryTrackTagForAuxiliaryImageType:");
        SEL auxIdentSel = NSSelectorFromString(@"metadataIdentifierForAuxiliaryImageType:");
        for (NSNumber *selVal in @[@0, @1]) {
            SEL probeSel = selVal.intValue == 0 ? auxMetaTagSel : auxIdentSel;
            if ([nuClass respondsToSelector:probeSel]) {
                NSMutableDictionary *vals = [NSMutableDictionary dictionary];
                for (NSInteger t = 0; t <= 16; ++t) {
                    id v = ((id (*)(id, SEL, NSInteger))objc_msgSend)(nuClass, probeSel, t);
                    if (v) vals[@(t).stringValue] = [v description];
                }
                auxMap[NSStringFromSelector(probeSel)] = vals;
            }
        }
    }
    // Also probe AVAssetTrack / CoreMedia metadata tag strings via dlsym.
    NSMutableDictionary *cmTags = [NSMutableDictionary dictionary];
    for (NSString *sym in @[
        @"kCMTagCollectionTag_VideoMap",
        @"kFigQuickTimeMetadataKey_VideoMapSmartStyleLinearThumbnail",
        @"AVMetadataQuickTimeMetadataKeyVideoMap",
    ]) {
        void *p = dlsym(RTLD_DEFAULT, sym.UTF8String);
        if (p) {
            CFTypeRef obj = *(CFTypeRef *)p;
            if (obj && CFGetTypeID(obj) == CFStringGetTypeID()) {
                cmTags[sym] = (__bridge NSString *)obj;
            }
        }
    }
    auxMap[@"cmTags"] = cmTags;
    out[@"probed"] = auxMap;
    NSData *json = [NSJSONSerialization dataWithJSONObject:out options:NSJSONWritingPrettyPrinted error:NULL];
    if (!json) return 9;
    fwrite(json.bytes, 1, json.length, stdout);
    puts("");
    return 0;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        for (NSString *framework in @[@"PhotoImaging", @"NeutrinoCore", @"PhotosFormats", @"PhotoLibraryServices", @"PhotosUICore", @"CMImaging"]) {
            NSString *path = [NSString stringWithFormat:@"/System/Library/PrivateFrameworks/%@.framework/%@", framework, framework];
            dlopen(path.UTF8String, RTLD_NOW | RTLD_GLOBAL);
        }
        if (argc >= 2 && strcmp(argv[1], "--probe-runtime-tags") == 0) {
            return ProbeRuntimeTags();
        }
        if (argc >= 2 && strcmp(argv[1], "--probe-style-capability") == 0) {
            return ProbeStyleCapability();
        }
        // Collect positional args and optional flags (--full-grid, --with-still, --intensity X, --cast NAME, --grain X).
        NSMutableArray<NSString *> *pos = [NSMutableArray array];
        BOOL fullGrid = NO, withStill = NO;
        double intensity = 1.0, grain = 1.0;
        NSString *cast = @"Standard";
        for (int i = 1; i < argc; ++i) {
            if (strcmp(argv[i], "--full-grid") == 0) {
                fullGrid = YES;
            } else if (strcmp(argv[i], "--with-still") == 0) {
                withStill = YES;
            } else if (strcmp(argv[i], "--intensity") == 0 && i + 1 < argc) {
                intensity = atof(argv[++i]);
            } else if (strcmp(argv[i], "--cast") == 0 && i + 1 < argc) {
                cast = @(argv[++i]);
            } else if (strcmp(argv[i], "--grain") == 0 && i + 1 < argc) {
                grain = atof(argv[++i]);
            } else {
                [pos addObject:@(argv[i])];
            }
        }
        if (pos.count != 6 && pos.count != 7) {
            fputs("usage: live-style-headless COVER MOV TONE COLOR ENABLED TEXTURE [EXPORT] [--full-grid] [--with-still] [--intensity V] [--cast NAME] [--grain V]\n", stderr);
            return 2;
        }
        NSError *error = nil;
        id renderer = Renderer([NSURL fileURLWithPath:pos[0]], [NSURL fileURLWithPath:pos[1]],
                               pos[2].doubleValue, pos[3].doubleValue, intensity, cast,
                               pos[4].intValue != 0, pos[5], grain, &error);
        if (!renderer) {
            fprintf(stderr, "Recipe or renderer error: %s\n", error.description.UTF8String ?: "no result");
            return 3;
        }
        return pos.count == 7 ? Export(renderer, [NSURL fileURLWithPath:pos[6]])
                              : Preview(renderer, [NSURL fileURLWithPath:pos[1]], fullGrid, withStill);
    }
}
