#import "XDStylesNative.h"
#import "LivePhotoVideo.h"
#import <CoreImage/CoreImage.h>
#import <CoreMedia/CoreMedia.h>
#import <ImageIO/ImageIO.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#import <dlfcn.h>
#import <stdio.h>

typedef struct { int64_t width, height; } XDNUSize;
@interface NSObject (XDStylesSPI)
+ (id)semanticStylePropertiesFromData:(NSData *)data fromVideo:(BOOL)video keyTime:(CMTime)time error:(NSError **)error;
+ (id)reverseSettingsForSemanticStyleProperties:(id)properties size:(XDNUSize)size;
+ (id)displayP3ColorSpace;
+ (CIImage *)generateThumbnailForImage:(CIImage *)image targetSize:(XDNUSize)size colorSpace:(id)space configuration:(id)config tuningParameters:(id)tuning error:(NSError **)error;
+ (CIImage *)applyStyle:(CIImage *)style toImage:(CIImage *)image thumbnail:(CIImage *)thumbnail target:(CIImage *)target deltaMap:(CIImage *)delta displacement:(CIImage *)displacement colorSpace:(id)space configuration:(id)config tuningParameters:(id)tuning noiseModel:(id)noise error:(NSError **)error;
- (id)initWithConfigurationDictionary:(id)dictionary;
- (id)styleEngineConfiguration;
+ (CGSize)coefficientPixelBufferSizeForConfiguration:(id)configuration float16:(BOOL)half;
@end

static void Require(BOOL condition, NSString *message) {
    if (!condition) @throw [NSException exceptionWithName:@"XDStylesUnavailable" reason:message userInfo:nil];
}

// Compare logical Objective-C ABI types, independently of argument stack offsets.
// Struct names are compiler labels; their exact field layout is checked.
static BOOL TypeMatches(const char *actual, const char *expected) {
    while (*actual && strchr("rnNoORV",*actual)) actual++;
    if (*expected == '{') {
        const char *a = strchr(actual, '='), *e = strchr(expected, '=');
        return *actual == '{' && a && e && strcmp(a,e) == 0;
    }
    return strcmp(actual, expected) == 0;
}
static void Check(Class cls, BOOL classMethod, SEL selector, const char *result, NSArray<NSString *> *args) {
    Method method = classMethod ? class_getClassMethod(cls,selector) : class_getInstanceMethod(cls,selector);
    Require(method != NULL, [NSString stringWithFormat:@"Missing Apple selector %@.%@",cls,NSStringFromSelector(selector)]);
    NSMethodSignature *s = [NSMethodSignature signatureWithObjCTypes:method_getTypeEncoding(method)];
    Require(s.numberOfArguments == args.count+2 && TypeMatches(s.methodReturnType,result), @"Unsupported Apple method ABI");
    for (NSUInteger i=0; i<args.count; i++) {
        Require(TypeMatches([s getArgumentTypeAtIndex:i+2],args[i].UTF8String),
                [NSString stringWithFormat:@"Unsupported argument ABI for %@: %s",NSStringFromSelector(selector),[s getArgumentTypeAtIndex:i+2]]);
    }
}

static CIContext *Context(CGColorSpaceRef space) {
    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    Require(device != nil,@"Metal is unavailable; no rendered result can be produced");
    return [CIContext contextWithMTLDevice:device options:@{
        kCIContextWorkingColorSpace:space ? (__bridge id)space : NSNull.null,
        kCIContextOutputColorSpace:space ? (__bridge id)space : NSNull.null,
        kCIContextWorkingFormat:@(kCIFormatRGBAf),kCIContextCacheIntermediates:@NO}];
}
static CIImage *Image(NSString *path) {
    CIImage *image = [CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:path]
        options:@{kCIImageApplyOrientationProperty:@NO,kCIImageExpandToHDR:@NO}];
    Require(image != nil, [@"Cannot decode image: " stringByAppendingString:path]);
    return image;
}
static CIImage *RawImage(NSString *path) {
    CIImage *image=[CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:path]
        options:@{kCIImageApplyOrientationProperty:@NO,kCIImageExpandToHDR:@NO,kCIImageColorSpace:NSNull.null}];
    Require(image!=nil,@"Cannot decode Styles auxiliary image");
    return image;
}
static CIImage *Canvas(CIImage *image, CGSize size) {
    CGRect r=image.extent;
    Require(!CGRectIsInfinite(r) && !CGRectIsEmpty(r),@"Invalid decoded extent");
    image=[image imageByApplyingTransform:CGAffineTransformMakeTranslation(-r.origin.x,-r.origin.y)];
    return [image imageByApplyingTransform:CGAffineTransformMakeScale(size.width/r.size.width,size.height/r.size.height)];
}
static NSDictionary *RenderRows(CIImage *image, CIContext *context, CGColorSpaceRef space, NSString *path, size_t rowLimit) {
    NSDictionary *facts;
    // Each full-resolution float buffer must be released before the next
    // representation is rendered in the persistent adapter process.
    @autoreleasepool {
    CGRect r=image.extent;
    size_t w=llround(r.size.width),h=llround(r.size.height);
    Require(w>0 && h>0 && w<=32768 && h<=32768 && w*h<=100000000,@"Image geometry exceeds the supported render limit");
    image=Canvas(image,CGSizeMake(w,h));
    size_t rows=MIN(h,rowLimit);
    NSMutableData *data=[NSMutableData dataWithLength:w*rows*16];
    size_t nonzero=0,black=0;
    NSString *temporary=[path stringByAppendingString:@".tmp"];
    FILE *file=fopen(temporary.fileSystemRepresentation,"wb");
    Require(file!=NULL,@"Cannot open rendered pixel output");
    @try {
        for(size_t y=0;y<h;y+=rows) {
            @autoreleasepool {
            size_t count=MIN(rows,h-y);
            // Bitmap rows are top-down; Core Image bounds use a lower-left
            // origin. Visit the top strip first to match full-frame readback.
            [context render:image toBitmap:data.mutableBytes rowBytes:w*16 bounds:CGRectMake(0,h-y-count,w,count) format:kCIFormatRGBAf colorSpace:space];
            const float *p=data.bytes;
            for(size_t i=0;i<w*count;i++) {
                BOOL zero=YES;
                for(size_t c=0;c<4;c++) { Require(isfinite(p[i*4+c]),@"Apple render returned non-finite pixels"); if(c<3 && p[i*4+c]!=0) { nonzero++;zero=NO; } }
                if(zero) black++;
            }
            Require(fwrite(data.bytes,1,w*count*16,file)==w*count*16,@"Cannot write rendered pixels");
            }
        }
        Require(nonzero>0,@"Apple render returned an empty image");
        int closed=fclose(file); file=NULL;
        Require(closed==0,@"Cannot finish rendered pixel output");
        Require(rename(temporary.fileSystemRepresentation,path.fileSystemRepresentation)==0,@"Cannot publish rendered pixels");
    } @finally {
        if(file) fclose(file);
        remove(temporary.fileSystemRepresentation);
    }
    facts=@{@"width":@(w),@"height":@(h),@"black_fraction":@((double)black/(w*h))};
    }
    return facts;
}

static NSDictionary *Render(CIImage *image, CIContext *context, CGColorSpaceRef space, NSString *path) {
    return RenderRows(image,context,space,path,SIZE_MAX);
}

static NSDictionary *DeltmEncoding(NSDictionary *stored) {
    NSDictionary *i = stored[@"i"];
    Require([i isKindOfClass:NSDictionary.class], @"Missing styles.plist LinearThumbnail i.Gain / Range");
    NSMutableDictionary *encoding = [NSMutableDictionary dictionary];
    for (NSString *key in @[@"Gain", @"OriginalRangeMin", @"OriginalRangeMax", @"4", @"h"]) {
        BOOL styleKey = [key isEqualToString:@"4"] || [key isEqualToString:@"h"];
        id value = (styleKey ? stored : i)[key];
        Require([value isKindOfClass:NSNumber.class] &&
                CFGetTypeID((__bridge CFTypeRef)value) != CFBooleanGetTypeID() &&
                isfinite([value doubleValue]),
            [NSString stringWithFormat:@"Missing or invalid styles.plist %@%@", styleKey ? @"" : @"i.", key]);
        encoding[key] = value;
    }
    return encoding;
}

static NSDictionary *ReadDeltmThumbnail(NSDictionary *request) {
    NSString *dir = request[@"output_path"];
    NSData *plist = [NSData dataWithContentsOfFile:[dir stringByAppendingPathComponent:@"styles.plist"]];
    Require(plist != nil, @"Missing still styles.plist for Live Photo");
    NSDictionary *stored = [NSPropertyListSerialization propertyListWithData:plist
        options:NSPropertyListImmutable format:NULL error:NULL];
    Require([stored isKindOfClass:NSDictionary.class], @"Invalid still styles.plist");
    NSDictionary *encoding = DeltmEncoding(stored);
    CIImage *thumbnail = RawImage([dir stringByAppendingPathComponent:@"linear.heic"]);
    NSDictionary *facts = Render(thumbnail, Context(NULL), NULL,
        [dir stringByAppendingPathComponent:@"thumbnail_codes.f32"]);
    return @{@"schema_version":@2, @"thumbnail":facts, @"linear_thumbnail_encoding":encoding};
}

static NSDictionary *Decode(NSDictionary *request, BOOL deLtm) {
    NSString *inputPath=request[@"input_path"],*dir=request[@"output_path"];
    NSData *plist=[NSData dataWithContentsOfFile:[dir stringByAppendingPathComponent:@"styles.plist"]];
    Require(plist != nil, @"Missing styles.plist");
    NSError *error=nil;
    NSDictionary *stored=[NSPropertyListSerialization propertyListWithData:plist options:NSPropertyListImmutable format:nil error:&error];
    Require([stored isKindOfClass:NSDictionary.class],error.description ?: @"Invalid Styles property list");
    Require([request[@"supported_metadata_versions"] containsObject:stored[@"0"]],
        [NSString stringWithFormat:@"Unsupported Styles metadata version 0.%@",stored[@"0"]]);
    NSDictionary *deltmEncoding = deLtm ? DeltmEncoding(stored) : nil;
    NSData *coeff=stored[@"1"];
    Require([coeff isKindOfClass:NSData.class] && coeff.length>0,@"Missing Styles coefficients");
    Require(dlopen("/System/Library/PrivateFrameworks/NeutrinoCore.framework/NeutrinoCore",RTLD_NOW|RTLD_LOCAL)!=NULL,@"NeutrinoCore is unavailable");
    Class propertiesClass=NSClassFromString(@"_NUSemanticStyleProperties"),reverse=NSClassFromString(@"NUStyleTransferReverseNode"),
        thumb=NSClassFromString(@"_NUStyleTransferThumbnailProcessor"),apply=NSClassFromString(@"_NUStyleTransferApplyProcessor"),
        configClass=NSClassFromString(@"_NUStyleEngineConfiguration"),processor=NSClassFromString(@"CMIStyleEngineProcessor"),spaceClass=NSClassFromString(@"NUColorSpace");
    Check(propertiesClass,YES,@selector(semanticStylePropertiesFromData:fromVideo:keyTime:error:),"@",@[@"@",@"B",@"{CMTime=qiIq}",@"^@"]);
    Check(reverse,YES,@selector(reverseSettingsForSemanticStyleProperties:size:),"@",@[@"@",@"{XDNUSize=qq}"]);
    Check(spaceClass,YES,@selector(displayP3ColorSpace),"@",@[]);
    Check(configClass,NO,@selector(initWithConfigurationDictionary:),"@",@[@"@"]);
    Check(configClass,NO,@selector(styleEngineConfiguration),"@",@[]);
    Check(processor,YES,@selector(coefficientPixelBufferSizeForConfiguration:float16:),"{CGSize=dd}",@[@"@",@"B"]);
    Check(thumb,YES,@selector(generateThumbnailForImage:targetSize:colorSpace:configuration:tuningParameters:error:),"@",@[@"@",@"{XDNUSize=qq}",@"@",@"@",@"@",@"^@"]);
    Check(apply,YES,@selector(applyStyle:toImage:thumbnail:target:deltaMap:displacement:colorSpace:configuration:tuningParameters:noiseModel:error:),"@",@[@"@",@"@",@"@",@"@",@"@",@"@",@"@",@"@",@"@",@"@",@"^@"]);
    id properties=[propertiesClass semanticStylePropertiesFromData:plist fromVideo:NO keyTime:kCMTimeInvalid error:&error];
    Require(properties!=nil,error.description ?: @"Apple rejected Styles metadata");
    CIImage *input=Image(inputPath);
    NSDictionary *settings=[reverse reverseSettingsForSemanticStyleProperties:properties size:(XDNUSize){llround(input.extent.size.width),llround(input.extent.size.height)}];
    NSDictionary *configuration=nil,*tuning=nil;
    for(id value in settings.allValues) if([value isKindOfClass:NSDictionary.class]) {
        if(value[@"spotlightCountX"]) configuration=value;
        if(value[@"WeightPlaneStandardDeviation"]) tuning=value;
    }
    Require(configuration && tuning,@"Apple did not supply a supported reverse configuration");
    id cfg=[[configClass alloc]initWithConfigurationDictionary:configuration];
    BOOL half=[stored[@"2"] boolValue];
    CGSize coeffSize=[processor coefficientPixelBufferSizeForConfiguration:[cfg styleEngineConfiguration] float16:half];
    Require(coeffSize.width>0 && coeffSize.height>0 && coeffSize.width*coeffSize.height*(half?2:4)==coeff.length,@"Styles coefficient length disagrees with native configuration");
    CIImage *style=[CIImage imageWithBitmapData:coeff bytesPerRow:llround(coeffSize.width)*(half?2:4) size:coeffSize format:half?kCIFormatRh:kCIFormatRf colorSpace:nil];
    CGImageSourceRef source=CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:inputPath],NULL);
    Require(source!=NULL,@"ImageIO cannot open source");
    NSDictionary *imageProperties=CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source,0,NULL)); CFRelease(source);
    int orientation=[imageProperties[(__bridge id)kCGImagePropertyOrientation] intValue] ?: 1;
    Require(orientation>=1 && orientation<=8,@"Missing or unsupported image orientation");
    NSUInteger edge=deLtm ? 0 : [request[@"max_edge"] unsignedIntegerValue];
    double scale=edge?fmin(1.,(double)edge/fmax(input.extent.size.width,input.extent.size.height)):1.;
    CGSize canvas=CGSizeMake(floor(input.extent.size.width*scale),floor(input.extent.size.height*scale));
    input=Canvas(input,canvas);
    // Auxiliary dimensions may differ from the primary. Map each independently.
    CIImage *delta=Canvas(RawImage([dir stringByAppendingPathComponent:@"delta.heic"]),canvas);
    id space=[spaceClass displayP3ColorSpace];
    XDNUSize thumbSize={[configuration[@"thumbnailWidth"] longLongValue],[configuration[@"thumbnailHeight"] longLongValue]};
    Require(thumbSize.width>0 && thumbSize.height>0,@"Invalid native reverse thumbnail size");
    CIImage *thumbnail=[thumb generateThumbnailForImage:input targetSize:thumbSize colorSpace:space configuration:configuration tuningParameters:tuning error:&error];
    Require(thumbnail!=nil,error.description ?: @"Native reverse thumbnail failed");
    CIImage *unstyled=[apply applyStyle:style toImage:input thumbnail:thumbnail target:nil deltaMap:delta displacement:nil colorSpace:space configuration:configuration tuningParameters:tuning noiseModel:nil error:&error];
    Require(unstyled!=nil,error.description ?: @"Native reverse Apply failed");
    CGColorSpaceRef linear=CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3);
    CIContext *context=Context(linear),*unmanaged=Context(NULL);
    if (deLtm) {
        NSDictionary *u = RenderRows(unstyled, context, linear, [dir stringByAppendingPathComponent:@"unstyled.f32"], 128);
        [context clearCaches];
        NSDictionary *sdr = RenderRows(input, context, linear, [dir stringByAppendingPathComponent:@"original_sdr.f32"], 128);
        [context clearCaches];
        NSMutableDictionary *sourceHDR = [NSMutableDictionary dictionary];
        @autoreleasepool {
            CIImage *hdr = [CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:inputPath]
                options:@{kCIImageApplyOrientationProperty:@NO,kCIImageExpandToHDR:@YES}];
            Require(hdr != nil && isfinite(hdr.contentHeadroom), @"Cannot observe the source HDR representation");
            sourceHDR[@"content_headroom"] = @(hdr.contentHeadroom);
            if (hdr.contentHeadroom > 1.0) {
                Require(CGSizeEqualToSize(hdr.extent.size, canvas), @"Source HDR geometry differs from coded SDR");
                sourceHDR[@"raster"] = RenderRows(Canvas(hdr, canvas), context, linear,
                    [dir stringByAppendingPathComponent:@"original_hdr.f32"], 128);
            }
        }
        [context clearCaches];
        CIImage *lt = RawImage([dir stringByAppendingPathComponent:@"linear.heic"]);
        NSDictionary *l = Render(lt, unmanaged, NULL, [dir stringByAppendingPathComponent:@"thumbnail_codes.f32"]);
        CGColorSpaceRelease(linear);
        return @{@"schema_version":@2, @"unstyled":u, @"sdr":sdr, @"thumbnail":l, @"source_hdr":sourceHDR,
            @"linear_thumbnail_encoding":deltmEncoding};
    }
    NSDictionary *u=Render(unstyled,context,linear,[dir stringByAppendingPathComponent:@"unstyled.f32"]);
    Render(input,context,linear,[dir stringByAppendingPathComponent:@"original_sdr.f32"]);
    // Store the original HDR as a baseline and a detail source, not as a scene reference.
    CIImage *hdr=[CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:inputPath] options:@{kCIImageApplyOrientationProperty:@NO,kCIImageExpandToHDR:@YES}];
    NSDictionary *b=Render(Canvas(hdr,canvas),context,linear,[dir stringByAppendingPathComponent:@"original_hdr.f32"]);
    CIImage *lt=RawImage([dir stringByAppendingPathComponent:@"linear.heic"]);
    // Unmanaged rendering preserves the stored Log-like values despite its ICC tag.
    NSDictionary *l=Render(lt,unmanaged,NULL,[dir stringByAppendingPathComponent:@"thumbnail_codes.f32"]);
    CGColorSpaceRelease(linear);
    NSMutableDictionary *facts=[@{@"schema_version":@2,@"metadata_version":stored[@"0"] ?: @(-1),@"orientation":@(orientation),
        @"unstyled":u,@"original_hdr":b,@"thumbnail":l,@"coefficient_bytes":@(coeff.length),@"coefficient_float16":@(half),
        @"configuration":configuration,@"tuning":tuning,@"os":NSProcessInfo.processInfo.operatingSystemVersionString,
        @"native_version":[[properties valueForKey:@"version"] description]} mutableCopy];
    NSMutableDictionary *encoding=[NSMutableDictionary new];
    for(NSString *key in @[@"linearGain",@"linearRangeMin",@"linearRangeMax"]) {
        Require([properties respondsToSelector:NSSelectorFromString(key)],@"Missing native Linear Thumbnail encoding property");
        id value=[properties valueForKey:key];
        Require([value isKindOfClass:NSNumber.class] && isfinite([value doubleValue]),@"Invalid native Linear Thumbnail encoding property");
        encoding[key]=value;
    }
    facts[@"linear_thumbnail_encoding"]=encoding;
    // Decode only documented-by-measurement buffers; no claim to invert GTC here.
    for(NSString *key in @[@"globalToneCurveData",@"lightMapData",@"linearLightMapData"]) {
        if([properties respondsToSelector:NSSelectorFromString(key)]) {
            id data=[properties valueForKey:key];
            if([data isKindOfClass:NSData.class]) {
                Require([data writeToFile:[dir stringByAppendingPathComponent:[key stringByAppendingString:@".bin"]] options:NSDataWritingAtomic error:&error],@"Cannot write native metadata buffer");
                facts[key]=@([data length]);
            }
        }
    }
    return facts;
}

static NSDictionary *Encode(NSDictionary *request) {
    NSString *path=request[@"input_path"],*out=request[@"output_path"];
    size_t w=[request[@"width"] unsignedLongValue],h=[request[@"height"] unsignedLongValue];
    NSData *data=[NSData dataWithContentsOfFile:path];
    Require(w>0 && h>0 && w<=32768 && h<=32768 && w*h<=100000000 && data.length==w*h*16,@"Invalid output pixel buffer");
    CGColorSpaceRef linear=CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3);
    CIContext *context=Context(linear);
    CIImage *image=[CIImage imageWithBitmapData:data bytesPerRow:w*16 size:CGSizeMake(w,h) format:kCIFormatRGBAf colorSpace:linear];
    int orientation=[request[@"orientation"] intValue] ?: 1;
    image=[image imageByApplyingOrientation:orientation];
    NSError *error=nil; NSURL *url=[NSURL fileURLWithPath:out];
    Require([out.pathExtension.lowercaseString isEqualToString:@"exr"],@"Linear diagnostic output requires an EXR destination");
    Require([context writeOpenEXRRepresentationOfImage:image toURL:url options:@{} error:&error],error.description ?: @"EXR encoding failed");
    CGColorSpaceRelease(linear);
    // Reopen and render the published representation to prove consumer decoding.
    CIImage *readback=[CIImage imageWithContentsOfURL:url options:@{kCIImageApplyOrientationProperty:@YES,kCIImageExpandToHDR:@YES}];
    const int inverse[]={0,1,2,3,4,5,8,7,6};
    readback=[readback imageByApplyingOrientation:inverse[orientation]];
    linear=CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3);
    NSDictionary *facts=Render(readback,Context(linear),linear,[request[@"readback_path"] stringByAppendingString:@".f32"]);
    CGColorSpaceRelease(linear);
    return @{@"schema_version":@2,@"readback":facts};
}

static NSDictionary *DecodeMatte(NSDictionary *request) {
    NSString *path=request[@"input_path"],*output=request[@"output_path"];
    size_t w=[request[@"width"]unsignedIntegerValue],h=[request[@"height"]unsignedIntegerValue];
    Require(w>0&&h>0&&w<=32768&&h<=32768&&w*h<=100000000,@"Invalid matte output geometry");
    CIImage *image=[CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:path] options:@{kCIImageApplyOrientationProperty:@NO,kCIImageColorSpace:NSNull.null}];
    Require(image!=nil,@"Cannot decode linked matte");
    CIContext *context=[CIContext contextWithOptions:@{kCIContextWorkingColorSpace:NSNull.null,kCIContextOutputColorSpace:NSNull.null}];
    NSMutableData *data=[NSMutableData dataWithLength:w*h*4];
    [context render:Canvas(image,CGSizeMake(w,h)) toBitmap:data.mutableBytes rowBytes:w*4 bounds:CGRectMake(0,0,w,h) format:kCIFormatRf colorSpace:NULL];
    float *pixels=data.mutableBytes;size_t nonzero=0;for(size_t i=0;i<w*h;i++){Require(isfinite(pixels[i]),@"Nonfinite matte");pixels[i]=fminf(fmaxf(pixels[i],0),1);nonzero+=pixels[i]>0;}
    NSError *error=nil;Require([data writeToFile:output options:NSDataWritingAtomic error:&error],error.description?:@"Matte pixel write failed");
    return @{@"schema_version":@2,@"width":@(w),@"height":@(h),@"positive_pixels":@(nonzero),@"orientation_applied":@NO,@"color_managed":@NO};
}

static NSDictionary *Readback(NSDictionary *request) {
    NSString *dir=request[@"output_path"],*path=request[@"input_path"];
    CGSize size=CGSizeMake([request[@"width"] doubleValue],[request[@"height"] doubleValue]);
    BOOL oriented=[request[@"apply_orientation"] boolValue];
    CGColorSpaceRef linear=CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3);
    CIContext *context=Context(linear);
    NSDictionary *sdr,*expanded;
    double contentHeadroom;
    @autoreleasepool {
    CIImage *base=[CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:path]
        options:@{kCIImageApplyOrientationProperty:@(oriented),kCIImageExpandToHDR:@NO}];
    Require(base!=nil,@"Cannot decode the SDR representation");
    if(oriented) Require(CGSizeEqualToSize(base.extent.size,size),@"SDR display geometry differs from the requested geometry");
    if(request[@"target_headroom"]) {
        double headroom=[request[@"target_headroom"]doubleValue];
        Require(isfinite(headroom)&&headroom>=1,@"Invalid requested readback headroom");
        CIImage *gain=[CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:path]
            options:@{kCIImageApplyOrientationProperty:@NO,kCIImageAuxiliaryHDRGainMap:@YES}];
        Require(gain!=nil,@"Cannot decode encoded HDR Gain Map");
        CIImage *image=[base imageByApplyingGainMap:gain headroom:(float)headroom];
        Require(image!=nil,@"Cannot apply encoded HDR Gain Map");
        NSDictionary *facts=RenderRows(Canvas(image,size),context,linear,[dir stringByAppendingPathComponent:@"published_target.f32"],128);
        CGColorSpaceRelease(linear);
        return @{@"schema_version":@2,@"target":facts,@"requested_headroom":@(headroom),@"hdr_content_headroom":@(image.contentHeadroom)};
    }
    sdr=RenderRows(Canvas(base,size),context,linear,[dir stringByAppendingPathComponent:@"published_sdr.f32"],128);
    }
    [context clearCaches];
    @autoreleasepool {
    CIImage *hdr=[CIImage imageWithContentsOfURL:[NSURL fileURLWithPath:path]
        options:@{kCIImageApplyOrientationProperty:@(oriented),kCIImageExpandToHDR:@YES}];
    Require(hdr!=nil,@"Cannot decode the HDR representation");
    if(oriented) Require(CGSizeEqualToSize(hdr.extent.size,size),@"HDR display geometry differs from the requested geometry");
    expanded=RenderRows(Canvas(hdr,size),context,linear,[dir stringByAppendingPathComponent:@"published_hdr.f32"],128);
    contentHeadroom=hdr.contentHeadroom;
    }
    [context clearCaches];
    CGColorSpaceRelease(linear);
    return @{@"schema_version":@2,@"sdr":sdr,@"hdr":expanded,@"hdr_content_headroom":@(contentHeadroom)};
}

@interface NSObject (XDDngStylesSPI)
+ (id)semanticStyleImageSettingsForScale:(XDNUSize)scale aspectRatio:(XDNUSize)ratio;
+ (id)styleTuningParametersForCast:(NSString *)cast;
+ (NSData *)stylePriorDataForCast:(NSString *)cast tone:(float)tone color:(float)color intensity:(float)intensity priorStrength:(float)strength;
- (CGSize)thumbnailSize;
+ (id)workingColorSpace;
+ (CIImage *)learnStyleFromInputThumbnail:(CIImage *)source targetThumbnail:(CIImage *)target colorSpace:(id)space configuration:(id)config tuningParameters:(id)tuning error:(NSError **)error;
+ (CGSize)hardwareStyleEngineCoefficientPixelBufferSizeForUseCase:(NSUInteger)useCase;
- (id)initWithOptionalMetalCommandQueue:(id<MTLCommandQueue>)queue useCase:(NSUInteger)useCase processingType:(NSUInteger)type optionalExternalMemoryResource:(id)memory;
- (OSType)coefficientsPixelBufferPixelFormat;
- (int)computeDeltaMapForSourcePixelBuffer:(CVPixelBufferRef)target targetPixelBuffer:(CVPixelBufferRef)source coefficients:(CVPixelBufferRef)coeff outputDeltaMapPixelBuffer:(CVPixelBufferRef)delta;
- (int)computeOriginalUnstyledPixelBufferFrom:(CVPixelBufferRef)source inputDeltaMapPixelBuffer:(CVPixelBufferRef)delta inputCoefficientsPixelBuffer:(CVPixelBufferRef)coeff outputUnstyledPixelBuffer:(CVPixelBufferRef)out;
@end

static NSDictionary *Raw9(NSDictionary *request) {
    Require(MTLCreateSystemDefaultDevice()!=nil,@"Metal is unavailable for RAW 9 rendering");
    CIRAWFilter *f=[CIRAWFilter filterWithImageURL:[NSURL fileURLWithPath:request[@"input_path"]]];
    Require([f.supportedDecoderVersions containsObject:CIRAWDecoderVersion9DNG],@"RAW9 DNG is unavailable for this file");
    f.orientation=kCGImagePropertyOrientationUp;
    f.scaleFactor=1;
    f.decoderVersion=CIRAWDecoderVersion9DNG;
    f.boostAmount=f.boostShadowAmount=f.shadowBias=f.localToneMapAmount=0;
    f.gamutMappingEnabled=f.lensCorrectionEnabled=f.highlightRecoveryEnabled=NO;
    f.contrastAmount=f.sharpnessAmount=f.detailAmount=f.despeckleAmount=0;
    f.luminanceNoiseReductionAmount=f.colorNoiseReductionAmount=f.moireReductionAmount=0;
    f.exposure=f.baselineExposure=0;
    f.extendedDynamicRangeAmount=2;
    CIImage *raw=f.outputImage;
    Require(raw && [f.decoderVersion isEqual:CIRAWDecoderVersion9DNG] && f.scaleFactor==1,@"Cannot render full-size linear RAW9");
    CGRect area=raw.extent;
    size_t w=[request[@"width"] unsignedIntValue],h=[request[@"height"] unsignedIntValue];
    Require(w && h && w<=1024 && h<=1024 && !CGRectIsEmpty(area) && !CGRectIsInfinite(area),@"Invalid RAW9 extent");
    raw=[raw imageByApplyingTransform:CGAffineTransformMakeTranslation(-area.origin.x,-area.origin.y)];
    double sy=h/area.size.height;
    raw=[raw imageByApplyingFilter:@"CILanczosScaleTransform" withInputParameters:@{@"inputScale":@(sy),@"inputAspectRatio":@(w/area.size.width/sy)}];
    CGColorSpaceRef linear=CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3);
    @try {
        NSDictionary *facts=Render([raw imageByCroppingToRect:CGRectMake(0,0,w,h)],Context(linear),linear,request[@"output_path"]);
        return @{@"schema_version":@2,@"raster":facts,@"temperature":@(f.neutralTemperature),
                 @"raw_width":@(area.size.width),@"raw_height":@(area.size.height)};
    } @finally { CGColorSpaceRelease(linear); }
}

static NSDictionary *FindSetting(id settings,NSString *name,NSString *marker) {
    if ([settings isKindOfClass:NSDictionary.class]) {
        id candidate=settings[name];
        if ([candidate isKindOfClass:NSDictionary.class] && candidate[marker]) return candidate;
        settings=[settings allValues];
    }
    if ([settings isKindOfClass:NSArray.class]) for(id item in settings) {
        NSDictionary *match=FindSetting(item,name,marker);
        if(match) return match;
    }
    return nil;
}

static void LoadStyleFrameworks(void) {
    for (NSString *name in @[@"NeutrinoCore",@"PhotoImaging",@"CMImaging"]) {
        NSString *path=[NSString stringWithFormat:@"/System/Library/PrivateFrameworks/%@.framework/%@",name,name];
        Require(dlopen(path.UTF8String,RTLD_NOW|RTLD_LOCAL)!=NULL, [@"Unavailable framework " stringByAppendingString:name]);
    }
}

static NSData *StyleInput(NSString *dir,NSString *name,NSUInteger bytes) {
    NSData *data=[NSData dataWithContentsOfFile:[dir stringByAppendingPathComponent:name]];
    Require(data.length==bytes, [@"Invalid Styles input " stringByAppendingString:name]);
    return data;
}

static NSDictionary *Learn(NSDictionary *request) {
    LoadStyleFrameworks();
    Class node=NSClassFromString(@"NUStyleTransferNode"),filter=NSClassFromString(@"PISemanticStyleFilter");
    Class cfg=NSClassFromString(@"_NUStyleEngineConfiguration"),space=NSClassFromString(@"NUColorSpace");
    Class thumb=NSClassFromString(@"_NUStyleTransferThumbnailProcessor"),learner=NSClassFromString(@"_NUStyleTransferLearnProcessor");
    Check(node,YES,@selector(semanticStyleImageSettingsForScale:aspectRatio:),"@",@[@"{XDNUSize=qq}",@"{XDNUSize=qq}"]);
    Check(filter,YES,@selector(styleTuningParametersForCast:),"@",@[@"@"]);
    Check(filter,YES,@selector(stylePriorDataForCast:tone:color:intensity:priorStrength:),"@",@[@"@",@"f",@"f",@"f",@"f"]);
    Check(cfg,NO,@selector(initWithConfigurationDictionary:),"@",@[@"@"]);
    Check(cfg,NO,@selector(thumbnailSize),"{CGSize=dd}",@[]);
    Check(space,YES,@selector(workingColorSpace),"@",@[]);
    Check(thumb,YES,@selector(generateThumbnailForImage:targetSize:colorSpace:configuration:tuningParameters:error:),"@",@[@"@",@"{XDNUSize=qq}",@"@",@"@",@"@",@"^@"]);
    Check(learner,YES,@selector(learnStyleFromInputThumbnail:targetThumbnail:colorSpace:configuration:tuningParameters:error:),"@",@[@"@",@"@",@"@",@"@",@"@",@"^@"]);
    NSString *dir=request[@"input_path"];
    id settings=[node semanticStyleImageSettingsForScale:(XDNUSize){1,1} aspectRatio:(XDNUSize){256,192}];
    NSMutableDictionary *config=[FindSetting(settings,@"configuration",@"spotlightCountX") mutableCopy];
    NSMutableDictionary *tuning=[FindSetting(settings,@"tuningParameters",@"LearningModulationStrength") mutableCopy];
    Require(config && tuning,@"Missing native Learn settings");
    [tuning addEntriesFromDictionary:[filter styleTuningParametersForCast:@"Standard"]];
    NSData *prior=[filter stylePriorDataForCast:@"Standard" tone:0 color:0 intensity:1 priorStrength:[tuning[@"StylePriorStrength"] floatValue]];
    Require(prior.length>0,@"Missing native Standard prior");
    config[@"priorMatrix"]=prior;
    config[@"useFloat16"]=@YES;
    config[@"applyDithering"]=@NO;
    config[@"applySyntheticNoise"]=@NO;
    id wrapper=[[cfg alloc] initWithConfigurationDictionary:config];
    CGSize size=[wrapper thumbnailSize];
    Require(size.width>0 && size.height>0 && size.width<=1024 && size.height<=1024,@"Invalid native Learn size");
    XDNUSize ts={llround(size.width),llround(size.height)};
    id color=[space workingColorSpace];
    CIContext *context=Context(NULL);
    NSError *error=nil;
    NSMutableArray *pair=[NSMutableArray array];
    CGColorSpaceRef linear=CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3);
    @try {
        for (NSString *name in @[@"source.f32",@"target.f32"]) {
            NSData *data=StyleInput(dir,name,256*192*16);
            CIImage *input=[CIImage imageWithBitmapData:data bytesPerRow:256*16 size:CGSizeMake(256,192) format:kCIFormatRGBAf colorSpace:linear];
            CIImage *guide=[thumb generateThumbnailForImage:input targetSize:ts colorSpace:color configuration:config tuningParameters:tuning error:&error];
            Require(guide!=nil,error.description ?: @"Native Learn thumbnail failed");
            [pair addObject:guide];
        }
    } @finally { CGColorSpaceRelease(linear); }
    CIImage *key=[learner learnStyleFromInputThumbnail:pair[0] targetThumbnail:pair[1] colorSpace:color configuration:config tuningParameters:tuning error:&error];
    Require(key && key.extent.size.width==160 && key.extent.size.height==162,error.description ?: @"Unsupported Learn coefficient geometry");
    NSMutableData *bytes=[NSMutableData dataWithLength:160*162*2];
    [context render:key toBitmap:bytes.mutableBytes rowBytes:320 bounds:key.extent format:kCIFormatRh colorSpace:NULL];
    Require([bytes writeToFile:request[@"output_path"] atomically:YES],@"Cannot save learned coefficients");
    return @{@"schema_version":@2,@"coefficient_bytes":@(bytes.length)};
}

static CVPixelBufferRef StyleBuffer(size_t w,size_t h,OSType fmt) {
    CVPixelBufferRef buffer=NULL;
    NSDictionary *attrs=@{(__bridge id)kCVPixelBufferIOSurfacePropertiesKey:@{},(__bridge id)kCVPixelBufferMetalCompatibilityKey:@YES};
    Require(CVPixelBufferCreate(NULL,w,h,fmt,(__bridge CFDictionaryRef)attrs,&buffer)==kCVReturnSuccess,@"Cannot allocate Styles pixel buffer");
    return buffer;
}

static void LoadBuffer(CVPixelBufferRef buffer,NSData *input) {
    OSType fmt=CVPixelBufferGetPixelFormatType(buffer);
    size_t width=CVPixelBufferGetWidth(buffer)*(fmt==kCVPixelFormatType_64RGBAHalf?4:1),height=CVPixelBufferGetHeight(buffer);
    Require(input.length==width*height*2,@"Invalid half buffer");
    Require(CVPixelBufferLockBaseAddress(buffer,0)==kCVReturnSuccess,@"Cannot map Styles input");
    const __fp16 *src=input.bytes;
    uint8_t *base=CVPixelBufferGetBaseAddress(buffer);
    for(size_t y=0;y<height;y++) {
        uint8_t *row=base+y*CVPixelBufferGetBytesPerRow(buffer);
        if(fmt==kCVPixelFormatType_OneComponent32Float) {
            for(size_t x=0;x<width;x++) ((float *)row)[x]=src[y*width+x];
        } else memcpy(row,src+y*width,width*2);
    }
    CVPixelBufferUnlockBaseAddress(buffer,0);
}

static void SaveBuffer(CVPixelBufferRef buffer,NSString *path) {
    size_t width=CVPixelBufferGetWidth(buffer)*4,height=CVPixelBufferGetHeight(buffer);
    NSMutableData *data=[NSMutableData dataWithLength:width*height*4];
    Require(CVPixelBufferLockBaseAddress(buffer,kCVPixelBufferLock_ReadOnly)==kCVReturnSuccess,@"Cannot map Styles output");
    const uint8_t *base=CVPixelBufferGetBaseAddress(buffer);
    float *out=data.mutableBytes;
    for(size_t y=0;y<height;y++) {
        const __fp16 *row=(const __fp16 *)(base+y*CVPixelBufferGetBytesPerRow(buffer));
        for(size_t x=0;x<width;x++) out[y*width+x]=row[x];
    }
    CVPixelBufferUnlockBaseAddress(buffer,kCVPixelBufferLock_ReadOnly);
    Require([data writeToFile:path atomically:YES],@"Cannot save Styles output");
}

static void FinishQueue(id<MTLCommandQueue> queue) {
    id<MTLCommandBuffer> command=[queue commandBuffer];
    [command commit];
    [command waitUntilCompleted];
    Require(command.status==MTLCommandBufferStatusCompleted,command.error.description ?: @"Styles compute failed");
}

static NSDictionary *Delta(NSDictionary *request) {
    LoadStyleFrameworks();
    Class cls=NSClassFromString(@"CMISmartStyleUtilitiesV1");
    Check(cls,YES,@selector(hardwareStyleEngineCoefficientPixelBufferSizeForUseCase:),"{CGSize=dd}",@[@"Q"]);
    Check(cls,NO,@selector(initWithOptionalMetalCommandQueue:useCase:processingType:optionalExternalMemoryResource:),"@",@[@"@",@"Q",@"Q",@"@"]);
    Check(cls,NO,@selector(coefficientsPixelBufferPixelFormat),"I",@[]);
    NSArray *buffers=@[@"^{__CVBuffer=}",@"^{__CVBuffer=}",@"^{__CVBuffer=}",@"^{__CVBuffer=}"];
    Check(cls,NO,@selector(computeDeltaMapForSourcePixelBuffer:targetPixelBuffer:coefficients:outputDeltaMapPixelBuffer:),"i",buffers);
    Check(cls,NO,@selector(computeOriginalUnstyledPixelBufferFrom:inputDeltaMapPixelBuffer:inputCoefficientsPixelBuffer:outputUnstyledPixelBuffer:),"i",buffers);
    CGSize size=[cls hardwareStyleEngineCoefficientPixelBufferSizeForUseCase:1];
    Require(size.width==160 && size.height==162,@"Unsupported native coefficient layout");
    id<MTLCommandQueue> queue=[MTLCreateSystemDefaultDevice() newCommandQueue];
    Require(queue!=nil,@"Metal unavailable for native Delta");
    id ops=[[cls alloc] initWithOptionalMetalCommandQueue:queue useCase:1 processingType:0 optionalExternalMemoryResource:nil];
    OSType fmt=[ops coefficientsPixelBufferPixelFormat];
    Require(fmt==kCVPixelFormatType_OneComponent16Half || fmt==kCVPixelFormatType_OneComponent32Float,@"Unsupported native coefficient format");
    CVPixelBufferRef src=NULL,aim=NULL,coeff=NULL,delta=NULL,replay=NULL;
    NSString *dir=request[@"input_path"],*out=request[@"output_path"];
    @try {
        src=StyleBuffer(256,192,kCVPixelFormatType_64RGBAHalf);
        aim=StyleBuffer(256,192,kCVPixelFormatType_64RGBAHalf);
        delta=StyleBuffer(256,192,kCVPixelFormatType_64RGBAHalf);
        replay=StyleBuffer(256,192,kCVPixelFormatType_64RGBAHalf);
        coeff=StyleBuffer(size.width,size.height,fmt);
        LoadBuffer(src,StyleInput(dir,@"source.f16",256*192*8));
        LoadBuffer(aim,StyleInput(dir,@"target.f16",256*192*8));
        LoadBuffer(coeff,StyleInput(dir,@"key.f16",51840));
        // CMI orders these arguments as unstyled reference, then styled input.
        Require([ops computeDeltaMapForSourcePixelBuffer:aim targetPixelBuffer:src coefficients:coeff outputDeltaMapPixelBuffer:delta]==0,@"Native Delta failed");
        FinishQueue(queue);
        Require([ops computeOriginalUnstyledPixelBufferFrom:src inputDeltaMapPixelBuffer:delta inputCoefficientsPixelBuffer:coeff outputUnstyledPixelBuffer:replay]==0,@"Native Delta replay failed");
        FinishQueue(queue);
        SaveBuffer(delta,[out stringByAppendingPathComponent:@"delta.f32"]);
        SaveBuffer(replay,[out stringByAppendingPathComponent:@"replay.f32"]);
    } @finally {
        CVPixelBufferRelease(src); CVPixelBufferRelease(aim); CVPixelBufferRelease(coeff);
        CVPixelBufferRelease(delta); CVPixelBufferRelease(replay);
    }
    return @{@"schema_version":@2};
}

NSDictionary *XDStylesPerform(NSDictionary *request, NSError **error) {
    NSDictionary *result=nil;
    NSError *failure=nil;
    @autoreleasepool {
    @try {
        if([request[@"operation"] isEqualToString:@"styles-decode-reverse"]) result=Decode(request, NO);
        else if([request[@"operation"] isEqualToString:@"styles-decode-deltm"]) result=Decode(request, YES);
        else if([request[@"operation"] isEqualToString:@"styles-readback"]) result=Readback(request);
        else if([request[@"operation"] isEqualToString:@"styles-decode-linear-thumbnail"]) result=ReadDeltmThumbnail(request);
        else if([request[@"operation"] isEqualToString:@"live-styles-decode"]) result=XDLivePhotoVideo(request, NO);
        else if([request[@"operation"] isEqualToString:@"live-hlg-readback"]) result=XDLivePhotoVideo(request, YES);
        else if([request[@"operation"] isEqualToString:@"styles-decode-matte"]) result=DecodeMatte(request);
        else if([request[@"operation"] isEqualToString:@"styles-raw9"]) result=Raw9(request);
        else if([request[@"operation"] isEqualToString:@"styles-learn"]) result=Learn(request);
        else if([request[@"operation"] isEqualToString:@"styles-delta"]) result=Delta(request);
        else if([request[@"operation"] isEqualToString:@"styles-thumbnail-codes"]) {
            NSDictionary *raster=Render(RawImage(request[@"input_path"]),Context(NULL),NULL,request[@"output_path"]);
            result=@{@"schema_version":@2,@"raster":raster};
        } else result=Encode(request);
    } @catch(NSException *exception) {
        failure=[NSError errorWithDomain:@"XDStylesNative" code:1 userInfo:@{NSLocalizedDescriptionKey:exception.reason ?: exception.name}];
    }
    }
    // Both objects must survive the operation's pool. NSError** is an
    // autoreleasing out parameter; assign it only after the pool has drained.
    if(error) *error=failure;
    return result;
}
