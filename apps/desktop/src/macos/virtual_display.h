// Private WindowServer types. Resolve by name so an OS change cannot prevent
// GDesk from launching. The desktop and each app have separate owners.
@protocol GDVirtualScreen
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
- (CGDirectDisplayID)displayID;
- (instancetype)initWithWidth:(NSUInteger)width height:(NSUInteger)height refreshRate:(double)hz;
- (void)setQueue:(dispatch_queue_t)queue;
@end

static bool gd_extended(CGDirectDisplayID display) {
    return display && CGDisplayIsActive(display) && !CGDisplayIsMain(display) &&
        !CGDisplayIsInMirrorSet(display) && !CGDisplayIsAsleep(display);
}

// Register the random descriptor identity before WindowServer publishes a
// screen, then bind it to the exact display ID. Keep the entry briefly during
// teardown because NSScreen/CGDisplay notifications arrive asynchronously.
// Neither the stable headless primary nor a foreign/mirrored output qualifies.
static NSMutableDictionary<NSNumber *, NSNumber *> *gd_app_display_registry(void) {
    static NSMutableDictionary<NSNumber *, NSNumber *> *registry;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ registry = [NSMutableDictionary new]; });
    return registry;
}

@interface GDAppDisplayIdentity : NSObject
@property(nonatomic) uint32_t serial;
@end
@implementation GDAppDisplayIdentity
- (void)dealloc {
    NSNumber *serial = @(_serial);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC),
                   dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        @synchronized(uh_privacy_lock()) { [gd_app_display_registry() removeObjectForKey:serial]; }
    });
}
@end

static GDAppDisplayIdentity *gd_register_app_display(void) {
    GDAppDisplayIdentity *identity = [GDAppDisplayIdentity new];
    @synchronized(uh_privacy_lock()) {
        do { identity.serial = arc4random() | 1; }
        while (gd_app_display_registry()[@(identity.serial)]);
        gd_app_display_registry()[@(identity.serial)] = @0;
    }
    return identity;
}

static bool gd_privacy_app_virtual(CGDirectDisplayID display) {
    if (!display || CGDisplayIsMain(display) || CGDisplayIsBuiltin(display)
        || CGDisplayIsInMirrorSet(display)
        || CGDisplayVendorNumber(display) != 0x4744 || CGDisplayModelNumber(display) != 1)
        return false;
    @synchronized(uh_privacy_lock()) {
        NSNumber *registered = gd_app_display_registry()[@(CGDisplaySerialNumber(display))];
        return registered && (!registered.unsignedIntValue || registered.unsignedIntValue == display);
    }
}

static bool gd_virtual_mode_valid(uint32_t width, uint32_t height) {
    return width >= 320 && width <= 2304 && height >= 240 && height <= 2304;
}

static id gd_virtual_settings(uint32_t width, uint32_t height, bool hidpi) {
    id settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
    id mode = [(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplayMode") alloc]
                  initWithWidth:width height:height refreshRate:60.0];
    if (!settings || !mode) return nil;
    [settings setValue:@(hidpi) forKey:@"hiDPI"];
    [settings setValue:@[mode] forKey:@"modes"];
    return settings;
}

// Register several valid, same-aspect modes for the persistent headless
// output. Keep the requested one, list largest first (WindowServer can
// refuse to publish a display if the first mode is far below its envelope),
// and avoid ambiguous adjacent 1x/2x widths. Temporary app screens retain
// the existing, independently verified geometry contract.
static bool gd_primary_dimensions(uint32_t w, uint32_t h, bool hidpi) {
    uint32_t scale = hidpi ? 2 : 1;
    uint64_t pw = (uint64_t)w * scale, ph = (uint64_t)h * scale;
    return w >= 320 && h >= 240 && pw <= 5120 && ph <= 5120 &&
        pw * ph <= 5120ull * 2880ull &&
        (!hidpi || (MIN(w,h) >= 525 && MAX(w,h) >= 800));
}

static NSArray<NSValue *> *gd_primary_sizes(uint32_t width, uint32_t height, bool hidpi) {
    if (!gd_primary_dimensions(width, height, hidpi)) return @[];
    NSMutableArray<NSValue *> *sizes = [NSMutableArray arrayWithObject:
        [NSValue valueWithSize:NSMakeSize(width,height)]];
    double scale = hidpi ? 2. : 1.;
    double maxRatio = MIN(2., MIN(5120./scale/MAX(width,height),
        sqrt((5120.*2880.)/(scale*scale*width*height))));
    // A modest mode table avoids over-registering modes. All candidates
    // follow the requested aspect and chosen backing scale.
    const double levels[] = {1., .9, .8, .75, .667, .6, .5};
    for (unsigned n=0; n<sizeof(levels)/sizeof(levels[0]); ++n) {
        uint32_t w = (uint32_t)floor(width * maxRatio * levels[n]);
        uint32_t h = (uint32_t)floor(height * maxRatio * levels[n]);
        if (!gd_primary_dimensions(w,h,hidpi)) continue;
        bool duplicate = false;
        for (NSValue *value in sizes) {
            NSSize other = value.sizeValue;
            uint32_t ow=(uint32_t)other.width, oh=(uint32_t)other.height;
            // Do not publish the known problematic 2x-minus-one collision.
            if ((w==ow && h==oh) || (hidpi &&
                (w==2*ow-1 || ow==2*w-1 || h==2*oh-1 || oh==2*h-1))) {
                duplicate=true; break;
            }
        }
        if (!duplicate) [sizes addObject:[NSValue valueWithSize:NSMakeSize(w,h)]];
    }
    [sizes sortUsingComparator:^NSComparisonResult(NSValue *a, NSValue *b) {
        NSSize x=a.sizeValue,y=b.sizeValue;
        double ax=x.width*x.height,ay=y.width*y.height;
        return ax>ay ? NSOrderedAscending : ax<ay ? NSOrderedDescending : NSOrderedSame;
    }];
    return sizes;
}

static id gd_primary_settings(uint32_t width, uint32_t height, bool hidpi) {
    id settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
    if (!settings) return nil;
    NSMutableArray *modes = [NSMutableArray array];
    for (NSValue *value in gd_primary_sizes(width,height,hidpi)) {
        NSSize size=value.sizeValue;
        id mode=[(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplayMode") alloc]
            initWithWidth:(NSUInteger)size.width height:(NSUInteger)size.height refreshRate:60.0];
        if (!mode) return nil;
        [modes addObject:mode];
    }
    if (!modes.count) return nil;
    [settings setValue:@(hidpi) forKey:@"hiDPI"];
    [settings setValue:modes forKey:@"modes"];
    return settings;
}

static bool gd_virtual_wait(CGDirectDisplayID display, uint32_t width, uint32_t height, bool hidpi) {
    for (int n = 0; n < 40; n++) {
        if (gd_extended(display)) {
            CGRect area = CGDisplayBounds(display);
            if (area.size.width == width && area.size.height == height) return true;
            // On narrow HiDPI screens WindowServer may choose the native 1x
            // mode for the same backing pixels. Allow it to settle first.
            if (hidpi && n >= 6 && area.size.width == 2 * width && area.size.height == 2 * height)
                return true;
        }
        usleep(25000);
    }
    return false;
}

// Some narrow HiDPI modes come up at native 1x, doubling the desktop
// in points. Prefer the requested logical size, keeping the working native
// mode if WindowServer cannot provide a smaller screen.
static bool gd_virtual_fit(id<GDVirtualScreen> screen, CGDirectDisplayID display,
                           uint32_t width, uint32_t height, bool hidpi) {
    bool settled = gd_virtual_wait(display, width, height, hidpi);
    if (settled && (!hidpi || CGDisplayBounds(display).size.width == width)) return true;
    // WindowServer can leave a different scaled mode selected even after
    // accepting the settings. Try the exact advertised mode on our own
    // extended display before abandoning the session.
    if (!gd_extended(display) || screen.displayID != display) return false;
    // Prefer the 2x backing mode before falling back to a 1x desktop.
    NSDictionary *options = @{(__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES};
    NSArray *modes = CFBridgingRelease(CGDisplayCopyAllDisplayModes(display, (__bridge CFDictionaryRef)options));
    for (id item in modes) {
        CGDisplayModeRef mode = (__bridge CGDisplayModeRef)item;
        if (CGDisplayModeGetWidth(mode) == width && CGDisplayModeGetHeight(mode) == height &&
            CGDisplayModeGetPixelWidth(mode) == (hidpi ? 2 : 1) * width &&
            CGDisplayModeGetPixelHeight(mode) == (hidpi ? 2 : 1) * height &&
            CGDisplaySetDisplayMode(display, mode, NULL) == kCGErrorSuccess &&
            gd_virtual_wait(display, width, height, false)) return true;
    }
    if (!hidpi) return false;
    id compact = gd_virtual_settings(width, height, false);
    if (compact && [screen applySettings:compact] && gd_virtual_wait(display, width, height, false))
        return true;
    id original = gd_virtual_settings(width, height, true);
    return original && [screen applySettings:original] && gd_virtual_wait(display, width, height, true);
}

// On a headless Mac the first virtual monitor replaces WindowServer's
// placeholder and becomes primary. Never stream that desktop as an app.
// The session can hold it as an anchor and stream a second, extended output.
@interface GDOwnedScreens : NSObject
@property(nonatomic, strong) id<GDVirtualScreen> output;
@property(nonatomic, strong) id<GDVirtualScreen> anchor;
@property(nonatomic) bool hidpi;
@end
@implementation GDOwnedScreens
- (void)dealloc { _output = nil; _anchor = nil; }
@end

static id<GDVirtualScreen> gd_make_screen(NSString *name, uint32_t width, uint32_t height,
                                          uint32_t dpi, int *reason) {
    bool hidpi = !dpi || dpi >= 144;
    id descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
    bool desktop = [name isEqualToString:@"GDesk Virtual Display"];
    id settings = desktop ? gd_primary_settings(width,height,hidpi) : gd_virtual_settings(width,height,hidpi);
    *reason = 7; if (!descriptor || !settings) return nil;
    [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
    [descriptor setValue:name forKey:@"name"];
    [descriptor setValue:@(0x4744) forKey:@"vendorID"];
    [descriptor setValue:@(desktop ? 2 : 1) forKey:@"productID"];
    GDAppDisplayIdentity *identity = desktop ? nil : gd_register_app_display();
    [descriptor setValue:@(desktop ? 0x47440001 : identity.serial) forKey:@"serialNum"];
    [descriptor setValue:@(desktop ? 5120 : 4608) forKey:@"maxPixelsWide"];
    [descriptor setValue:@(desktop ? 5120 : 4608) forKey:@"maxPixelsHigh"];
    double dpiValue = dpi >= 72 && dpi <= 1000 ? dpi : (hidpi ? 220 : 110);
    double mm = 25.4 * (hidpi ? 2 : 1) / dpiValue;
    [descriptor setValue:[NSValue valueWithSize:NSMakeSize(width * mm, height * mm)] forKey:@"sizeInMillimeters"];
    id<GDVirtualScreen> screen = [(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
    *reason = 8; if (!screen) return nil;
    if (identity) {
        @synchronized(uh_privacy_lock()) {
            gd_app_display_registry()[@(identity.serial)] = @(screen.displayID);
        }
        static char identityKey;
        objc_setAssociatedObject(screen, &identityKey, identity, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    *reason = 9; if (![screen applySettings:settings]) return nil;
    return screen;
}

void *gd_virtual_create(uint32_t width, uint32_t height, uint32_t dpi, uint32_t *display, int *reason) {
    @autoreleasepool {
        if (!display || !reason) return NULL;
        *reason = 1; if (!gd_virtual_mode_valid(width, height)) return NULL;
        *reason = 2; if (!AXIsProcessTrusted()) return NULL;
        *reason = 3; if (!CGPreflightScreenCaptureAccess()) return NULL;
        *reason = 4; if (!CGPreflightPostEventAccess()) return NULL;
        *reason = 5; if (uh_app_desktop_state() != 1) return NULL;
        bool protected = uh_privacy_active();
        *reason = 6; if (protected && !uh_privacy_layout_verified()) return NULL;
        @try {
            CGDirectDisplayID previous = CGMainDisplayID();
            CGSize prior = CGDisplayBounds(previous).size;
            bool hidpi = !dpi || dpi >= 144;
            CGDisplayModeRef mode = CGDisplayCopyDisplayMode(previous);
            bool priorHIDPI = mode && CGDisplayModeGetPixelWidth(mode) > prior.width;
            if (mode) CGDisplayModeRelease(mode);
            // If the new display replaces a headless placeholder, all local
            // windows move onto it. Preserve their logical desktop dimensions.
            bool preserve = gd_virtual_mode_valid((uint32_t)prior.width, (uint32_t)prior.height);
            uint32_t startW = preserve ? (uint32_t)prior.width : width;
            uint32_t startH = preserve ? (uint32_t)prior.height : height;
            uint32_t startDPI = preserve ? (priorHIDPI ? 220 : 110) : dpi;
            id<GDVirtualScreen> first = gd_make_screen(@"GDesk", startW, startH, startDPI, reason);
            if (!first) return NULL;
            CGDirectDisplayID number = first.displayID;
            *reason = 10;
            if (!number) return NULL;
            for (int n = 0; n < 20 && !CGDisplayIsActive(number); n++) usleep(25000);
            GDOwnedScreens *lease = [GDOwnedScreens new];
            if (gd_extended(number)) {
                if ((startW != width || startH != height || (!startDPI || startDPI >= 144) != hidpi) &&
                    ![first applySettings:gd_virtual_settings(width,height,hidpi)]) return NULL;
                if (!gd_virtual_fit(first,number,width,height,hidpi)) return NULL;
                lease.output=first;
            } else {
                // Only anchor a verified new singleton display with the old
                // primary's geometry. Never commandeer a physical monitor.
                uint32_t count = 0;
                if (protected || !preserve || number == previous || !CGDisplayIsActive(number) ||
                    CGMainDisplayID()!=number || CGDisplayIsInMirrorSet(number) ||
                    CGGetActiveDisplayList(0,NULL,&count) != kCGErrorSuccess || count!=1 ||
                    uh_app_desktop_state()!=1) return NULL;
                id<GDVirtualScreen> second=gd_make_screen(@"GDesk App",width,height,dpi,reason);
                if (!second) return NULL;
                *reason=10;
                if (!second.displayID || second.displayID==number ||
                    !gd_virtual_fit(second,second.displayID,width,height,hidpi)) return NULL;
                lease.anchor=first; lease.output=second;
            }
            if (protected && (!gd_privacy_app_virtual(lease.output.displayID)
                || !uh_privacy_layout_verified())) { *reason=6; return NULL; }
            *display=lease.output.displayID; lease.hidpi=hidpi; *reason=0;
            return (__bridge_retained void *)lease;
        } @catch(NSException *e) {
            *reason=11; NSLog(@"GDesk virtual display unavailable: %@", e.name);
            return NULL;
        }
    }
}

bool gd_virtual_resize(void *handle, CGDirectDisplayID display,
                              uint32_t width, uint32_t height, uint32_t dpi) {
    @autoreleasepool {
        if (!handle || !gd_virtual_mode_valid(width, height) || !gd_extended(display) ||
            uh_app_desktop_state() != 1) return false;
        bool protected = uh_privacy_active();
        if (protected && (!gd_privacy_app_virtual(display) || !uh_privacy_layout_verified())) return false;
        @try {
            id<GDVirtualScreen> screen = [(__bridge GDOwnedScreens *)handle output];
            if (screen.displayID != display) return false;
            CGRect previous = CGDisplayBounds(display);
            CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
            GDOwnedScreens *lease = (__bridge GDOwnedScreens *)handle;
            bool previousHidpi = current ? CGDisplayModeGetPixelWidth(current) > previous.size.width : lease.hidpi;
            if (current) CGDisplayModeRelease(current);
            id settings = gd_virtual_settings(width, height, !dpi || dpi >= 144);
            if (settings && [screen applySettings:settings] && gd_virtual_fit(screen, display, width, height, !dpi || dpi >= 144)
                && (!protected || (gd_privacy_app_virtual(display) && uh_privacy_layout_verified()))) {
                lease.hidpi = !dpi || dpi >= 144;
                return true;
            }
            if (gd_extended(display)) {
                id rollback = gd_virtual_settings((uint32_t)previous.size.width,
                                                  (uint32_t)previous.size.height, previousHidpi);
                if (rollback && [screen applySettings:rollback])
                    gd_virtual_wait(display, (uint32_t)previous.size.width, (uint32_t)previous.size.height, previousHidpi);
            }
        } @catch (NSException *exception) {
            NSLog(@"GDesk virtual display resize unavailable: %@", exception.name);
        }
        return false;
    }
}

void gd_virtual_release(void *handle) {
    @autoreleasepool {
        if (handle) CFRelease(handle);
    }
}

// The primary owner's only native state. It lives on the helper's main
// thread, independently of the capture and app session processes.
static id<GDVirtualScreen> gd_primary;

static bool gd_exact_mode(CGDirectDisplayID d, uint32_t w, uint32_t h, uint32_t scale) {
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(d);
    if (!mode) return false;
    bool exact = CGDisplayModeGetWidth(mode) == w && CGDisplayModeGetHeight(mode) == h &&
        CGDisplayModeGetPixelWidth(mode) == w * scale && CGDisplayModeGetPixelHeight(mode) == h * scale &&
        CGSizeEqualToSize(CGDisplayBounds(d).size, CGSizeMake(w,h));
    CGDisplayModeRelease(mode);
    return exact;
}

// Unknown outputs count as real. A sleeping panel is still connected.
// WindowServer can expose an EDID-less placeholder even with no monitor.
static bool gd_topology(CGDirectDisplayID *physical, CGDirectDisplayID *desktop) {
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    *physical = *desktop = 0;
    if (CGGetOnlineDisplayList(64, ids, &count) != kCGErrorSuccess || count >= 64) return false;
    for (uint32_t i = 0; i < count; ++i) {
        CGDirectDisplayID d = ids[i];
        if (!d || !CGDisplayIsOnline(d)) return false;
        uint32_t vendor = CGDisplayVendorNumber(d), model = CGDisplayModelNumber(d);
        if (vendor == 0x4744 && model == 2 && CGDisplaySerialNumber(d) == 0x47440001) {
            *desktop = d;
            continue;
        }
        if (vendor == 0x4744 && model == 1) continue; // temporary app output
        if (!CGDisplayIsBuiltin(d) && (model == 0x76697274 /* 'virt' */ ||
            (vendor == 0x756e6b6e && model == 0x717 && CGDisplaySerialNumber(d) == 0))) continue;
        if (!*physical || CGDisplayIsMain(d) || !CGDisplayIsActive(*physical)) *physical = d;
    }
    return true;
}

int gd_headless_probe(uint32_t w, uint32_t h, uint32_t scale) {
    @autoreleasepool {
        CGDirectDisplayID p, d;
        if (!gd_topology(&p,&d)) return -1;
        if (p) return d && CGDisplayIsMain(d) ? 2 : 1;
        if (!d) return 0;
        return CGDisplayIsMain(d) && CGDisplayIsActive(d) && gd_exact_mode(d,w,h,scale) ? 3 : 2;
    }
}

// Translate the whole arrangement, preserving relative origins. Never save
// temporary display coordinates in the user's persistent physical layout.
static bool gd_promote(CGDirectDisplayID d) {
    if (!CGDisplayIsActive(d) || CGDisplayIsAsleep(d)) return false;
    if (CGDisplayIsMain(d)) return true;
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    if (CGGetActiveDisplayList(64,ids,&count) != kCGErrorSuccess || count >= 64) return false;
    CGPoint delta = CGDisplayBounds(d).origin;
    CGDisplayConfigRef cfg = NULL;
    if (CGBeginDisplayConfiguration(&cfg) != kCGErrorSuccess) return false;
    for (uint32_t i = 0; i < count; ++i) {
        CGPoint origin = CGDisplayBounds(ids[i]).origin;
        if (CGDisplayIsInMirrorSet(ids[i]) ||
            CGConfigureDisplayOrigin(cfg,ids[i],origin.x-delta.x,origin.y-delta.y) != kCGErrorSuccess) {
            CGCancelDisplayConfiguration(cfg);
            return false;
        }
    }
    return CGCompleteDisplayConfiguration(cfg,kCGConfigureForSession) == kCGErrorSuccess &&
        CGDisplayIsMain(d);
}

// A headless primary has its own stable vendor/product/serial identity.
// On macOS 26 WindowServer can acknowledge CGDisplaySetDisplayMode and then
// immediately reload the saved config, reverting the selected HiDPI mode.
// Persist ONLY the lone GDesk-owned headless output, never a physical screen
// or a transient single-app arrangement.
static bool gd_only_primary(CGDirectDisplayID d) {
    CGDirectDisplayID physical,desktop;
    uint32_t count=0;
    return gd_topology(&physical,&desktop) && !physical && desktop==d &&
        CGDisplayIsMain(d) && CGDisplayIsActive(d) && !CGDisplayIsInMirrorSet(d) &&
        CGGetActiveDisplayList(0,NULL,&count)==kCGErrorSuccess && count==1;
}

// Called in a short-lived process, never by the CGVirtualDisplay owner.
// Recheck topology immediately before committing so a newly attached or
// mirrored physical display cannot be modified by a permanent transaction.
static CGDisplayModeRef gd_copy_primary_mode(CGDirectDisplayID d, uint32_t w, uint32_t h, uint32_t scale) {
    NSDictionary *options=@{(__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes:@YES};
    NSArray *modes=CFBridgingRelease(CGDisplayCopyAllDisplayModes(d,(__bridge CFDictionaryRef)options));
    for (id item in modes) {
        CGDisplayModeRef m=(__bridge CGDisplayModeRef)item;
        if (CGDisplayModeGetWidth(m)==w && CGDisplayModeGetHeight(m)==h &&
            CGDisplayModeGetPixelWidth(m)==w*scale && CGDisplayModeGetPixelHeight(m)==h*scale &&
            CGDisplayModeIsUsableForDesktopGUI(m)) return CGDisplayModeRetain(m);
    }
    return NULL;
}

int gd_headless_set_mode(CGDirectDisplayID d, uint32_t w, uint32_t h, uint32_t scale) {
    @autoreleasepool {
        if ((scale!=1 && scale!=2) || !gd_primary_dimensions(w,h,scale==2) || !gd_only_primary(d)) return -1;
        CGDisplayModeRef mode=gd_copy_primary_mode(d,w,h,scale);
        if (!mode) return -2;
        CGDisplayConfigRef cfg=NULL;
        CGError error=CGBeginDisplayConfiguration(&cfg);
        if (error==kCGErrorSuccess) {
            error=CGConfigureDisplayWithDisplayMode(cfg,d,mode,NULL);
            if (error==kCGErrorSuccess && gd_only_primary(d)) {
                // Standalone headless displays have no physical topology to
                // preserve. Persist this specific output to defeat stale
                // WindowServer mode restoration after the first frame.
                error=CGCompleteDisplayConfiguration(cfg,kCGConfigurePermanently);
            } else {
                CGCancelDisplayConfiguration(cfg);
                if (error==kCGErrorSuccess) error=kCGErrorFailure;
            }
        }
        CGDisplayModeRelease(mode);
        if (error!=kCGErrorSuccess) NSLog(@"GDesk headless display mode transaction failed: %d",error);
        return error;
    }
}

bool gd_headless_actual(uint32_t *out) {
    if (!out) return false;
    CGDirectDisplayID p,d;
    if (!gd_topology(&p,&d) || !d) return false;
    CGDisplayModeRef mode=CGDisplayCopyDisplayMode(d);
    if (!mode) return false;
    out[0]=(uint32_t)CGDisplayModeGetWidth(mode);out[1]=(uint32_t)CGDisplayModeGetHeight(mode);
    out[2]=(uint32_t)CGDisplayModeGetPixelWidth(mode);out[3]=(uint32_t)CGDisplayModeGetPixelHeight(mode);
    CGDisplayModeRelease(mode);
    return true;
}

static bool gd_run_mode_helper(CGDirectDisplayID d,uint32_t w,uint32_t h,uint32_t scale) {
    @try {
        if (!gd_only_primary(d)) return false;
        NSTask *task=[NSTask new];
        NSString *exe=NSProcessInfo.processInfo.arguments.firstObject;
        if (!exe.length || !exe.isAbsolutePath) return false;
        task.executableURL=[NSURL fileURLWithPath:exe];
        task.arguments=@[@"--headless-set-mode",[@(d) stringValue],[@(w) stringValue],
            [@(h) stringValue],[@(scale) stringValue]];
        task.standardInput=NSFileHandle.fileHandleWithNullDevice;
        task.standardOutput=NSFileHandle.fileHandleWithNullDevice;
        NSError *error=nil;
        if (![task launchAndReturnError:&error]) {
            NSLog(@"GDesk headless mode helper launch failed: %@",error.localizedDescription);
            return false;
        }
        for (int i=0;i<60 && task.running;i++) usleep(100000);
        if (task.running) {
            [task terminate];
            NSLog(@"GDesk headless mode helper timed out");
            return false;
        }
        if (task.terminationStatus!=0) NSLog(@"GDesk headless mode helper exit: %d",task.terminationStatus);
        return task.terminationStatus==0;
    } @catch(NSException *e) {
        NSLog(@"GDesk headless mode helper unavailable: %@",e.name);
        return false;
    }
}

static bool gd_primary_has_mode(CGDirectDisplayID d,uint32_t w,uint32_t h,uint32_t scale) {
    CGDisplayModeRef mode=gd_copy_primary_mode(d,w,h,scale);
    if (!mode) return false;
    CGDisplayModeRelease(mode);
    return true;
}

// One sample per 100 ms. This pure state transition is tested using a
// trace matching the one-second HiDPI revert seen on macOS 15.
static int gd_mode_stability(int *stable, bool exact) {
    if (exact) return ++*stable>=30 ? 1 : 0;
    if (*stable>=6) { *stable=0; return -1; }
    *stable=0;
    return 0;
}

static bool gd_primary_mode(CGDirectDisplayID d, uint32_t w, uint32_t h, uint32_t scale) {
    if (!gd_only_primary(d)) return false;
    // WindowServer publishes a new mode table asynchronously. Wait for the
    // usable exact mode rather than interpreting an early success as settled.
    for (int i=0;i<30 && !gd_primary_has_mode(d,w,h,scale);i++) {
        if (!gd_only_primary(d)) return false;
        usleep(100000);
    }
    if (!gd_primary_has_mode(d,w,h,scale)) {
        NSLog(@"GDesk headless display: requested usable mode not published (%ux%u @%ux)",w,h,scale);
        return false;
    }
    for (int attempt=0;attempt<2;attempt++) {
        if (!gd_run_mode_helper(d,w,h,scale)) return false;
        int stable=0;
        // The observed M1/macOS 15 revert occurs after about one second.
        // Require three seconds of continuous exact readback, not six samples.
        for (int i=0;i<45;i++) {
            if (!gd_only_primary(d)) return false;
            int state=gd_mode_stability(&stable,gd_exact_mode(d,w,h,scale));
            if (state>0) return true;
            if (state<0) break; // a delayed revert; resubmit once
            usleep(100000);
        }
    }
    NSLog(@"GDesk headless display: mode reverted or did not settle (%ux%u @%ux)",w,h,scale);
    return false;
}

// 0 = owner can exit, 1 = retained, -1 = retry without dropping a live display.
int gd_headless_update(bool enabled, uint32_t w, uint32_t h, uint32_t scale) {
    @autoreleasepool {
        @try {
            CGDirectDisplayID p,d;
            if (!gd_topology(&p,&d)) return -1;
            if (p || !enabled) {
                if (gd_primary && p && CGDisplayIsMain(gd_primary.displayID)) {
                    // A newly plugged mirror already receives the primary's
                    // signal. Releasing its owner lets the physical sink take over.
                    if (CGDisplayMirrorsDisplay(p) != gd_primary.displayID && !gd_promote(p))
                        return -1;
                    if (!CGDisplayIsOnline(p) || CGDisplayIsAsleep(p)) return -1;
                }
                gd_primary = nil;
                return 0;
            }
            if (!uh_app_desktop_state() || (scale != 1 && scale != 2) ||
                !gd_primary_dimensions(w,h,scale==2)) return -1;
            bool created=false;
            if (gd_primary && !d && !CGDisplayIsOnline(gd_primary.displayID)) {
                gd_primary = nil; // WindowServer reset the display during sleep
            }
            if (!gd_primary) {
                if (d) return 0; // another owner, never adopt a foreign handle
                int reason;
                gd_primary = gd_make_screen(@"GDesk Virtual Display",w,h,scale==2 ? 220 : 110,&reason);
                if (!gd_primary) return -1;
                created=true;
                d = gd_primary.displayID;
                for (int i=0; i<40 && !CGDisplayIsActive(d); i++) usleep(25000);
            }
            CGDirectDisplayID current;
            if (!gd_topology(&p,&current) || p || current != gd_primary.displayID || !current ||
                CGDisplayIsInMirrorSet(current) || !gd_promote(current)) return -1;
            // Never cycle through a rejected mode every poll. A different
            // request, a successful readback or a new display allows retry.
            static uint32_t failedID, failedW, failedH, failedScale;
            if (!created && gd_exact_mode(current,w,h,scale)) { failedID = 0; return 1; }
            // An app virtual display or newly connected physical screen must
            // never be included in a permanent mode configuration. Defer.
            if (!gd_only_primary(current)) return -1;
            if (failedID == current && failedW == w && failedH == h && failedScale == scale) return -1;
            CGDisplayModeRef old = CGDisplayCopyDisplayMode(current);
            if (!old) return -1;
            uint32_t ow = (uint32_t)CGDisplayModeGetWidth(old), oh = (uint32_t)CGDisplayModeGetHeight(old);
            bool retina = CGDisplayModeGetPixelWidth(old) == 2*ow;
            CGDisplayModeRelease(old);
            // A slider change can often select a mode already in the table;
            // do not rebuild the virtual display or republish its table then.
            bool published=created || gd_primary_has_mode(current,w,h,scale);
            if (!published) {
                id settings = gd_primary_settings(w,h,scale==2);
                published=settings && [gd_primary applySettings:settings];
            }
            if (published && gd_primary_mode(current,w,h,scale)) {
                failedID=0; return 1;
            }
            failedID = current; failedW = w; failedH = h; failedScale = scale;
            uint32_t oldScale=retina ? 2 : 1;
            if (gd_only_primary(current) && !gd_exact_mode(current,ow,oh,oldScale)) {
                bool available=gd_primary_has_mode(current,ow,oh,oldScale);
                if (!available) {
                    id restore = gd_primary_settings(ow,oh,retina);
                    available=restore && [gd_primary applySettings:restore];
                }
                if (available) gd_primary_mode(current,ow,oh,oldScale);
            }
            return -1;
        } @catch(NSException *e) {
            NSLog(@"GDesk virtual primary unavailable: %@",e.name);
            return -1;
        }
    }
}
