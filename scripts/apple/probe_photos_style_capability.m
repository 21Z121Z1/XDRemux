#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#import <dlfcn.h>
#import <zlib.h>
#import <sys/utsname.h>

static NSData *Deflate(NSData *input) {
    z_stream s = {0};
    deflateInit2(&s, 1, Z_DEFLATED, -MAX_WBITS, 8, Z_DEFAULT_STRATEGY);
    NSMutableData *out = [NSMutableData dataWithLength:compressBound(input.length)];
    s.next_in = (Bytef *)input.bytes; s.avail_in = (uInt)input.length;
    s.next_out = out.mutableBytes; s.avail_out = (uInt)out.length;
    int rc = deflate(&s, Z_FINISH); out.length = s.total_out; deflateEnd(&s);
    return rc == Z_STREAM_END ? out : nil;
}

static id LoadRecipe(NSData *recipe, NSString *fmtVer, id imports, NSError **err) {
    id obj = [NSClassFromString(@"PLPhotoEditPersistenceManager") new];
    SEL sel = NSSelectorFromString(@"loadPhotoEditData:formatIdentifier:formatVersion:importProperties:error:");
    id (*fn)(id, SEL, id, id, id, id, NSError**) = (void *)[obj methodForSelector:sel];
    return fn(obj, sel, recipe, @"com.apple.photo", fmtVer, imports, err);
}

int main(void) {
    @autoreleasepool {
        struct utsname un; uname(&un);
        NSLog(@"uname machine=%s", un.machine);
        for (NSString *fw in @[@"PhotoImaging", @"NeutrinoCore", @"PhotosFormats", @"PhotoLibraryServices", @"PhotosUICore", @"CMImaging"]) {
            NSString *p = [NSString stringWithFormat:@"/System/Library/PrivateFrameworks/%@.framework/%@", fw, fw];
            void *h = dlopen(p.UTF8String, RTLD_NOW | RTLD_GLOBAL);
            printf("dlopen %s -> %s\n", fw.UTF8String, h ? "OK" : (dlerror() ?: "fail"));
        }
        unsigned int n = 0;
        Class *list = objc_copyClassList(&n);
        NSMutableArray *styleCtrls = [NSMutableArray array];
        for (unsigned int i = 0; i < n; i++) {
            NSString *ns = @(class_getName(list[i]));
            if ([ns hasSuffix:@"AdjustmentController"] && ([ns containsString:@"Style"] || [ns containsString:@"Photographic"])) {
                [styleCtrls addObject:ns];
            }
        }
        free(list);
        [styleCtrls sortUsingSelector:@selector(compare:)];
        printf("Style adjustment controllers: %s\n", [[styleCtrls componentsJoinedByString:@", "] UTF8String]);

        // availableKeys on empty recipe
        for (NSString *fmtVer in @[@"1.12", @"1.10"]) {
            NSDictionary *doc = @{
                @"metadata": @{@"orientation": @1, @"masterWidth": @1024, @"masterHeight": @1024},
                @"formatVersion": @1,
                @"versionInfo": @{@"appVersion": @"XDRemux", @"schemaRevision": @0, @"platform": @"macOS"},
                @"adjustments": @[]
            };
            NSData *recipe = Deflate([NSJSONSerialization dataWithJSONObject:doc options:0 error:nil]);
            NSError *err = nil;
            id ctrl = LoadRecipe(recipe, fmtVer, nil, &err);
            printf("empty fmt=%s ok=%d err=%s\n", fmtVer.UTF8String, ctrl != nil, err ? [[err localizedDescription] UTF8String] : "nil");
            if (ctrl && [ctrl respondsToSelector:NSSelectorFromString(@"availableKeys")]) {
                id (*g)(id, SEL) = (void *)[ctrl methodForSelector:NSSelectorFromString(@"availableKeys")];
                @try {
                    id v = g(ctrl, NSSelectorFromString(@"availableKeys"));
                    NSArray *ks = [v isKindOfClass:[NSSet class]] ? [[(NSSet *)v allObjects] sortedArrayUsingSelector:@selector(compare:)] : v;
                    NSMutableArray *matched = [NSMutableArray array];
                    for (id k in ks) { NSString *s = [k description]; if ([s rangeOfString:@"t" options:0].location != NSNotFound && ([s containsString:@"yle"] || [s containsString:@"tyle"])) [matched addObject:s]; }
                    printf("  style-like availableKeys: %s\n", [[matched componentsJoinedByString:@", "] UTF8String]);
                } @catch (NSException *e) { printf("  availableKeys threw %s\n", e.reason.UTF8String); }
            }
        }

        // Matrix test identifiers / formatVersions / imports
        id importsNil = nil;
        SEL impSel = NSSelectorFromString(@"importPropertiesWithEXIFOrientation:");
        Class impCls = NSClassFromString(@"PLPhotoEditImportProperties");
        id (*ifn)(id, SEL, NSInteger) = (void *)[impCls methodForSelector:impSel];
        id importsVal = ifn(impCls, impSel, 1);

        NSArray *ids = @[@"SemanticStyle", @"PhotographicStyle", @"semanticStyle"];
        NSArray *fmts = @[@"1.12", @"1.10", @"1.8"];
        for (NSString *ident in ids) {
            for (NSString *fmtVer in fmts) {
                for (int impMode = 0; impMode < 2; impMode++) {
                    id imp = impMode == 0 ? importsNil : importsVal;
                    NSDictionary *doc = @{
                        @"metadata": @{@"orientation": @1, @"masterWidth": @1024, @"masterHeight": @1024},
                        @"formatVersion": @1,
                        @"versionInfo": @{@"appVersion": @"XDRemux", @"schemaRevision": @0, @"platform": @"macOS"},
                        @"adjustments": @[@{@"identifier": ident, @"settings": @{@"version": @1, @"tone": @0, @"color": @0, @"enabled": @YES, @"cast": @"Standard", @"intensity": @1}, @"enabled": @YES, @"formatVersion": @1, @"formatIdentifier": @"com.apple.photo"}]
                    };
                    NSData *recipe = Deflate([NSJSONSerialization dataWithJSONObject:doc options:0 error:nil]);
                    NSError *err = nil;
                    id ctrl = LoadRecipe(recipe, fmtVer, imp, &err);
                    printf("case ident=%s fmt=%s imp=%d ok=%d err=%s\n", ident.UTF8String, fmtVer.UTF8String, impMode, ctrl != nil, err ? [[err localizedDescription] UTF8String] : "nil");
                }
            }
        }
        fflush(stdout);
    }
    return 0;
}
