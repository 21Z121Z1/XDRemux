#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#import <dlfcn.h>
#import <zlib.h>

static NSData *Deflate(NSData *input) {
    z_stream s = {0};
    deflateInit2(&s, 1, Z_DEFLATED, -MAX_WBITS, 8, Z_DEFAULT_STRATEGY);
    NSMutableData *out = [NSMutableData dataWithLength:compressBound(input.length)];
    s.next_in = (Bytef *)input.bytes; s.avail_in = (uInt)input.length;
    s.next_out = out.mutableBytes; s.avail_out = (uInt)out.length;
    int rc = deflate(&s, Z_FINISH); out.length = s.total_out; deflateEnd(&s);
    return rc == Z_STREAM_END ? out : nil;
}

static id LoadRecipe(NSData *recipe, NSString *fmtVer, NSError **err) {
    id obj = [NSClassFromString(@"PLPhotoEditPersistenceManager") new];
    SEL sel = NSSelectorFromString(@"loadPhotoEditData:formatIdentifier:formatVersion:importProperties:error:");
    id (*fn)(id, SEL, id, id, id, id, NSError**) = (void *)[obj methodForSelector:sel];
    return fn(obj, sel, recipe, @"com.apple.photo", fmtVer, nil, err);
}

int main(void) {
    @autoreleasepool {
        for (NSString *fw in @[@"PhotoImaging", @"NeutrinoCore", @"PhotosFormats", @"PhotoLibraryServices", @"PhotosUICore", @"CMImaging"]) {
            NSString *p = [NSString stringWithFormat:@"/System/Library/PrivateFrameworks/%@.framework/%@", fw, fw];
            dlopen(p.UTF8String, RTLD_NOW | RTLD_GLOBAL);
        }

        // Introspect PISemanticStyleAdjustmentController & schema
        Class cls = NSClassFromString(@"PISemanticStyleAdjustmentController");
        id ctrl = [cls new];
        unsigned int mcount = 0;
        Method *methods = class_copyMethodList(cls, &mcount);
        NSMutableArray *names = [NSMutableArray array];
        for (unsigned int i = 0; i < mcount; i++) {
            NSString *n = NSStringFromSelector(method_getName(methods[i]));
            if ([n rangeOfString:@"key" options:NSCaseInsensitiveSearch].location != NSNotFound ||
                [n rangeOfString:@"schema" options:NSCaseInsensitiveSearch].location != NSNotFound ||
                [n rangeOfString:@"setting" options:NSCaseInsensitiveSearch].location != NSNotFound ||
                [n rangeOfString:@"format" options:NSCaseInsensitiveSearch].location != NSNotFound ||
                [n rangeOfString:@"version" options:NSCaseInsensitiveSearch].location != NSNotFound) {
                [names addObject:n];
            }
        }
        free(methods);
        printf("SemanticStyleCtrl methods: %s\n", [[names componentsJoinedByString:@", "] UTF8String]);
        for (NSString *prop in @[@"adjustmentSchema", @"schema", @"supportedSettings", @"supportedSettingKeys", @"settingKeys", @"keys", @"adjustmentKey"]) {
            SEL s = NSSelectorFromString(prop);
            if ([ctrl respondsToSelector:s]) {
                @try {
                    id (*fn)(id, SEL) = (void *)[ctrl methodForSelector:s];
                    id val = fn(ctrl, s);
                    printf("  ctrl.%s => %s\n", prop.UTF8String, [[val description] UTF8String]);
                } @catch (NSException *e) {
                    printf("  ctrl.%s threw %s\n", prop.UTF8String, e.name.UTF8String);
                }
            }
        }

        // Try adjustment schema class lookups
        for (NSString *schemaClsName in @[@"PIAdjustmentSchemaRegistry", @"NUAdjustmentSchemaRegistry", @"NUAdjustmentSchema"]) {
            Class sc = NSClassFromString(schemaClsName);
            printf("class %s exists=%d\n", schemaClsName.UTF8String, sc != nil);
        }

        NSMutableArray *cases = [NSMutableArray array];
        // Different settings
        NSArray *settingsVariants = @[
            @{@"name": @"empty_settings", @"v": @{}},
            @{@"name": @"no_version_cast", @"v": @{@"tone": @0, @"color": @0, @"intensity": @1}},
            @{@"name": @"v1_t_c_i", @"v": @{@"version": @1, @"tone": @0, @"color": @0, @"intensity": @1}},
            @{@"name": @"with_key_default", @"v": @{@"version": @1, @"key": @"default", @"tone": @0, @"color": @0, @"intensity": @1}},
            @{@"name": @"with_key_standard", @"v": @{@"version": @1, @"key": @"standard", @"tone": @0, @"color": @0, @"intensity": @1}},
            @{@"name": @"with_cast_lower", @"v": @{@"version": @1, @"cast": @"standard", @"tone": @0, @"color": @0, @"intensity": @1}},
            @{@"name": @"with_cast_0", @"v": @{@"version": @1, @"cast": @0, @"tone": @0, @"color": @0, @"intensity": @1}},
            @{@"name": @"version_0", @"v": @{@"version": @0, @"tone": @0, @"color": @0, @"intensity": @1}}
        ];
        for (NSDictionary *sv in settingsVariants) {
            [cases addObject:@{@"label": sv[@"name"], @"ident": @"SemanticStyle", @"adjfmt": @1, @"docfmt": @1, @"settings": sv[@"v"]}];
        }
        for (NSNumber *adjFmt in @[@0, @2, @3, @4]) {
            [cases addObject:@{@"label": [NSString stringWithFormat:@"adjfmt_%@", adjFmt], @"ident": @"SemanticStyle", @"adjfmt": adjFmt, @"docfmt": @1, @"settings": @{@"version": @1, @"tone": @0, @"color": @0, @"intensity": @1}}];
        }
        for (id docFmt in @[@0, @2, @3, @4, @"1.0", @"1.8", @"1.12"]) {
            [cases addObject:@{@"label": [NSString stringWithFormat:@"docfmt_%@", docFmt], @"ident": @"SemanticStyle", @"adjfmt": @1, @"docfmt": docFmt, @"settings": @{@"version": @1, @"tone": @0, @"color": @0, @"intensity": @1}}];
        }

        for (NSDictionary *c in cases) {
            NSDictionary *doc = @{
                @"metadata": @{@"orientation": @1, @"masterWidth": @1024, @"masterHeight": @1024},
                @"formatVersion": c[@"docfmt"],
                @"versionInfo": @{@"appVersion": @"XDRemux", @"schemaRevision": @0, @"platform": @"macOS"},
                @"adjustments": @[@{
                    @"identifier": c[@"ident"],
                    @"settings": c[@"settings"],
                    @"enabled": @YES,
                    @"formatVersion": c[@"adjfmt"],
                    @"formatIdentifier": @"com.apple.photo"
                }]
            };
            NSData *recipe = Deflate([NSJSONSerialization dataWithJSONObject:doc options:0 error:nil]);
            NSError *err = nil;
            id ctrl2 = LoadRecipe(recipe, @"1.12", &err);
            printf("MATRIX label=%s ok=%d err=%s\n", [c[@"label"] UTF8String], ctrl2 != nil, err ? [[err localizedDescription] UTF8String] : "nil");
        }
        fflush(stdout);
    }
    return 0;
}
