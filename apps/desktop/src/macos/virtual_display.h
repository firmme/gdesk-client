// Private WindowServer types. Resolve by name so an OS change cannot prevent
// GDesk from launching. Only the owning app session retains the display.
@protocol GDVirtualScreen
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
- (CGDirectDisplayID)displayID;
- (instancetype)initWithWidth:(NSUInteger)width height:(NSUInteger)height refreshRate:(double)hz;
- (void)setQueue:(dispatch_queue_t)queue;
@end

typedef void (*GDSetWindowLocation)(CGEventRef, CGPoint);
static GDSetWindowLocation gd_window_location(void) {
    static GDSetWindowLocation set = NULL;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ set = (GDSetWindowLocation)dlsym(RTLD_DEFAULT, "CGEventSetWindowLocation"); });
    return set;
}

static bool gd_extended(CGDirectDisplayID display) {
    return display && CGDisplayIsActive(display) && !CGDisplayIsMain(display) &&
        !CGDisplayIsInMirrorSet(display) && !CGDisplayIsAsleep(display);
}

void *gd_virtual_create(uint32_t width, uint32_t height, uint32_t *display) {
    @autoreleasepool {
        if (!gd_window_location() || !AXIsProcessTrusted() || !CGPreflightScreenCaptureAccess() ||
            !CGPreflightPostEventAccess() || uh_app_desktop_state() != 1) return NULL;
        // Adding an uncovered display would invalidate a parked privacy session.
        @synchronized(uh_privacy_lock()) {
            if (uh_privacy_window_ids().count) return NULL;
        }
        @try {
            id descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
            id settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
            if (!descriptor || !settings) return NULL;
            [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
            [descriptor setValue:@"GDesk" forKey:@"name"];
            [descriptor setValue:@(0x4744) forKey:@"vendorID"];
            [descriptor setValue:@1 forKey:@"productID"];
            [descriptor setValue:@(arc4random() | 1) forKey:@"serialNum"];
            [descriptor setValue:@(width * 2) forKey:@"maxPixelsWide"];
            [descriptor setValue:@(height * 2) forKey:@"maxPixelsHigh"];
            [descriptor setValue:[NSValue valueWithSize:NSMakeSize(width * 0.23, height * 0.23)]
                          forKey:@"sizeInMillimeters"];
            id mode = [(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplayMode") alloc]
                          initWithWidth:width height:height refreshRate:60.0];
            if (!mode) return NULL;
            [settings setValue:@YES forKey:@"hiDPI"];
            [settings setValue:@[mode] forKey:@"modes"];
            id<GDVirtualScreen> screen = [(id<GDVirtualScreen>)[NSClassFromString(@"CGVirtualDisplay") alloc]
                                              initWithDescriptor:descriptor];
            if (!screen || ![screen applySettings:settings]) return NULL;
            for (int n = 0; n < 40; n++) {
                usleep(25000);
                CGDirectDisplayID number = screen.displayID;
                if (gd_extended(number) && CGDisplayBounds(number).size.width >= width) {
                    *display = number;
                    return (__bridge_retained void *)screen;
                }
            }
        } @catch (NSException *exception) {
            NSLog(@"GDesk virtual display unavailable: %@", exception.name);
        }
        return NULL;
    }
}

void gd_virtual_release(void *handle) {
    @autoreleasepool {
        if (handle) CFRelease(handle);
    }
}
