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
    if (!gd_virtual_wait(display, width, height, hidpi)) return false;
    if (!hidpi || CGDisplayBounds(display).size.width == width) return true;
    // Prefer the 2x backing mode before falling back to a 1x desktop.
    NSDictionary *options = @{(__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES};
    NSArray *modes = CFBridgingRelease(CGDisplayCopyAllDisplayModes(display, (__bridge CFDictionaryRef)options));
    for (id item in modes) {
        CGDisplayModeRef mode = (__bridge CGDisplayModeRef)item;
        if (CGDisplayModeGetWidth(mode) == width && CGDisplayModeGetHeight(mode) == height &&
            CGDisplayModeGetPixelWidth(mode) == 2 * width &&
            CGDisplaySetDisplayMode(display, mode, NULL) == kCGErrorSuccess &&
            gd_virtual_wait(display, width, height, false)) return true;
    }
    id compact = gd_virtual_settings(width, height, false);
    if (compact && [screen applySettings:compact] && gd_virtual_wait(display, width, height, false))
        return true;
    id original = gd_virtual_settings(width, height, true);
    return original && [screen applySettings:original] && gd_virtual_wait(display, width, height, true);
}

void *gd_virtual_create(uint32_t width, uint32_t height, uint32_t dpi, uint32_t *display) {
    @autoreleasepool {
        if (!display || !gd_virtual_mode_valid(width, height) || !AXIsProcessTrusted() || !CGPreflightScreenCaptureAccess() ||
            !CGPreflightPostEventAccess() || uh_app_desktop_state() != 1) return NULL;
        // Adding an uncovered display would invalidate a parked privacy session.
        @synchronized(uh_privacy_lock()) {
            if (uh_privacy_window_ids().count) return NULL;
        }
        @try {
            id descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
            bool hidpi = !dpi || dpi >= 144;
            double dpiValue = dpi >= 72 && dpi <= 1000 ? dpi : (hidpi ? 220 : 110);
            double pixelsPerPoint = hidpi ? 2 : 1;
            id settings = gd_virtual_settings(width, height, hidpi);
            if (!descriptor || !settings) return NULL;
            [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
            [descriptor setValue:@"GDesk" forKey:@"name"];
            [descriptor setValue:@(0x4744) forKey:@"vendorID"];
            [descriptor setValue:@1 forKey:@"productID"];
            [descriptor setValue:@(arc4random() | 1) forKey:@"serialNum"];
            // Descriptor maxima are fixed for the lifetime of this display.
            [descriptor setValue:@4608 forKey:@"maxPixelsWide"];
            [descriptor setValue:@4608 forKey:@"maxPixelsHigh"];
            double mmPerPoint = 25.4 * pixelsPerPoint / dpiValue;
            [descriptor setValue:[NSValue valueWithSize:NSMakeSize(width * mmPerPoint, height * mmPerPoint)]
                          forKey:@"sizeInMillimeters"];
            id<GDVirtualScreen> screen = [(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplay") alloc]
                                              initWithDescriptor:descriptor];
            if (!screen || ![screen applySettings:settings]) return NULL;
            CGDirectDisplayID number = screen.displayID;
            if (gd_virtual_fit(screen, number, width, height, hidpi)) {
                *display = number;
                return (__bridge_retained void *)screen;
            }
        } @catch (NSException *exception) {
            NSLog(@"GDesk virtual display unavailable: %@", exception.name);
        }
        return NULL;
    }
}

static bool gd_virtual_resize(void *handle, CGDirectDisplayID display,
                              uint32_t width, uint32_t height, uint32_t dpi) {
    @autoreleasepool {
        if (!handle || !gd_virtual_mode_valid(width, height) || !gd_extended(display) ||
            uh_app_desktop_state() != 1) return false;
        @synchronized(uh_privacy_lock()) {
            if (uh_privacy_window_ids().count) return false;
        }
        @try {
            id<GDVirtualScreen> screen = (__bridge id<GDVirtualScreen>)handle;
            if (screen.displayID != display) return false;
            CGRect previous = CGDisplayBounds(display);
            CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
            if (!current) return false;
            bool previousHidpi = CGDisplayModeGetPixelWidth(current) > previous.size.width;
            CGDisplayModeRelease(current);
            id settings = gd_virtual_settings(width, height, !dpi || dpi >= 144);
            if (settings && [screen applySettings:settings] && gd_virtual_fit(screen, display, width, height, !dpi || dpi >= 144)) return true;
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
