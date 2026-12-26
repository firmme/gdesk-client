// Private WindowServer types. Resolve by name so an OS change cannot prevent
// GDesk from launching. Only the owning app session retains the display.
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
    id settings = gd_virtual_settings(width, height, hidpi);
    *reason = 7; if (!descriptor || !settings) return nil;
    [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
    [descriptor setValue:name forKey:@"name"];
    [descriptor setValue:@(0x4744) forKey:@"vendorID"];
    [descriptor setValue:@1 forKey:@"productID"];
    [descriptor setValue:@(arc4random() | 1) forKey:@"serialNum"];
    [descriptor setValue:@4608 forKey:@"maxPixelsWide"];
    [descriptor setValue:@4608 forKey:@"maxPixelsHigh"];
    double dpiValue = dpi >= 72 && dpi <= 1000 ? dpi : (hidpi ? 220 : 110);
    double mm = 25.4 * (hidpi ? 2 : 1) / dpiValue;
    [descriptor setValue:[NSValue valueWithSize:NSMakeSize(width * mm, height * mm)] forKey:@"sizeInMillimeters"];
    id<GDVirtualScreen> screen = [(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
    *reason = 8; if (!screen) return nil;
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
        @synchronized(uh_privacy_lock()) {
            *reason = 6; if (uh_privacy_window_ids().count) return NULL;
        }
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
                if (!preserve || number == previous || !CGDisplayIsActive(number) ||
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
        @synchronized(uh_privacy_lock()) {
            if (uh_privacy_window_ids().count) return false;
        }
        @try {
            id<GDVirtualScreen> screen = [(__bridge GDOwnedScreens *)handle output];
            if (screen.displayID != display) return false;
            CGRect previous = CGDisplayBounds(display);
            CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
            GDOwnedScreens *lease = (__bridge GDOwnedScreens *)handle;
            bool previousHidpi = current ? CGDisplayModeGetPixelWidth(current) > previous.size.width : lease.hidpi;
            if (current) CGDisplayModeRelease(current);
            id settings = gd_virtual_settings(width, height, !dpi || dpi >= 144);
            if (settings && [screen applySettings:settings] && gd_virtual_fit(screen, display, width, height, !dpi || dpi >= 144)) {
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
