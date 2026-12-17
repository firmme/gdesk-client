#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#include <dlfcn.h>
#include <stdbool.h>

uint32_t uh_awake(bool display) {
    IOPMAssertionID id = kIOPMNullAssertionID;
    CFStringRef reason = CFSTR("GDesk remote access");
    if (display) {
        // A display assertion alone does not wake an already sleeping panel.
        IOPMAssertionID activity = kIOPMNullAssertionID;
        // This one-shot activity expires with the display idle timer.
        IOPMAssertionDeclareUserActivity(reason, kIOPMUserActiveLocal, &activity);
    }
    CFStringRef type = display ? kIOPMAssertionTypePreventUserIdleDisplaySleep
                               : kIOPMAssertionTypePreventUserIdleSystemSleep;
    return IOPMAssertionCreateWithName(type, kIOPMAssertionLevelOn, reason, &id)
        == kIOReturnSuccess ? id : kIOPMNullAssertionID;
}

void uh_release_power(uint32_t id) {
    IOPMAssertionRelease(id);
}

// The output owns the Rust context until the final pending callback returns.
// Screen and audio samples share a serial queue.
extern void uh_frame(void *, const uint8_t *, size_t, const uint8_t *, size_t);
extern void uh_audio(void *, const float *, const float *, size_t);
extern void uh_failure(void *);
extern void uh_release(void *);

@interface UHOutput : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic) void *context;
@property(nonatomic) uint32_t displayID;
@property(nonatomic) size_t width, height;
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic) BOOL stopped;
@end

static NSObject *uh_privacy_lock(void) {
    static NSObject *lock = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ lock = [NSObject new]; });
    return lock;
}

static NSMutableArray<UHOutput *> *uh_active_outputs(void) {
    static NSMutableArray<UHOutput *> *outputs = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ outputs = [NSMutableArray new]; });
    return outputs;
}

static NSMutableSet<NSNumber *> *uh_privacy_window_ids(void) {
    static NSMutableSet<NSNumber *> *ids = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ ids = [NSMutableSet new]; });
    return ids;
}

static NSMutableArray<NSWindow *> *g_privacy_windows = nil;
static void (*g_privacy_disconnect_cb)(void *) = NULL;
static void *g_privacy_disconnect_ctx = NULL;
static int64_t g_privacy_remote_tag = 0;

static NSArray<SCWindow *> *uh_excluded_windows(SCShareableContent *content, NSSet<NSNumber *> *ids) {
    if (ids.count == 0) return @[];
    NSMutableArray<SCWindow *> *excluded = [NSMutableArray arrayWithCapacity:ids.count];
    for (SCWindow *w in content.windows) {
        if ([ids containsObject:@(w.windowID)]) {
            [excluded addObject:w];
        }
    }
    return excluded;
}

@implementation UHOutput
- (void)dealloc { uh_release(_context); }

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    uh_failure(_context);
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    if (!CMSampleBufferDataIsReady(sample)) return;
    if (type == SCStreamOutputTypeAudio) {
        const AudioStreamBasicDescription *fmt =
            CMAudioFormatDescriptionGetStreamBasicDescription(CMSampleBufferGetFormatDescription(sample));
        if (!fmt || fmt->mChannelsPerFrame != 2 || fmt->mBitsPerChannel != 32 ||
            !(fmt->mFormatFlags & kAudioFormatFlagIsFloat)) return;
        struct { AudioBufferList list; AudioBuffer extra; } buffers;
        CMBlockBufferRef block = NULL;
        if (CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(sample, NULL, &buffers.list,
                sizeof(buffers), NULL, NULL, 0, &block) != noErr) return;
        AudioBuffer *b = buffers.list.mBuffers;
        if (buffers.list.mNumberBuffers == 2 && b[0].mData && b[1].mData) {
            uh_audio(_context, b[0].mData, b[1].mData,
                     MIN(b[0].mDataByteSize,b[1].mDataByteSize)/sizeof(float));
        } else if (buffers.list.mNumberBuffers == 1 && b[0].mData) {
            uh_audio(_context, b[0].mData, NULL, b[0].mDataByteSize/(2*sizeof(float)));
        }
        if (block) CFRelease(block);
        return;
    }
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image || CVPixelBufferGetPlaneCount(image) != 2 ||
        CVPixelBufferGetWidth(image) != _width || CVPixelBufferGetHeight(image) != _height ||
        CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return;
    uh_frame(_context, CVPixelBufferGetBaseAddressOfPlane(image, 0),
             CVPixelBufferGetBytesPerRowOfPlane(image, 0),
             CVPixelBufferGetBaseAddressOfPlane(image, 1),
             CVPixelBufferGetBytesPerRowOfPlane(image, 1));
    CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
}
@end

void *uh_start(void *context, uint32_t display, size_t width, size_t height,
               int fps, bool cursor, bool audio) {
    @autoreleasepool {
        UHOutput *output = [UHOutput new];
        output.context = context;
        output.displayID = display;
        output.width = width;
        output.height = height;
        @synchronized(uh_privacy_lock()) {
            [uh_active_outputs() addObject:output];
        }
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO
          completionHandler:^(SCShareableContent *content, NSError *error) {
            @synchronized(output) {
                if (output.stopped) return;
                SCDisplay *target = nil;
                for (SCDisplay *d in content.displays) {
                    if (d.displayID == display) target = d;
                }
                if (error || !target) { uh_failure(context); return; }
                NSSet<NSNumber *> *excludedIds = nil;
                @synchronized(uh_privacy_lock()) {
                    excludedIds = [uh_privacy_window_ids() copy];
                }
                NSArray<SCWindow *> *excluded = uh_excluded_windows(content, excludedIds);
                SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:excluded];
                SCStreamConfiguration *cfg = [SCStreamConfiguration new];
                cfg.width = width;
                cfg.height = height;
                cfg.scalesToFit = YES;
                cfg.preservesAspectRatio = NO;
                cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
                cfg.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
                cfg.minimumFrameInterval = CMTimeMake(1, fps);
                cfg.showsCursor = cursor;
                cfg.capturesAudio = audio;
                cfg.excludesCurrentProcessAudio = YES;
                cfg.sampleRate = 48000;
                cfg.channelCount = 2;
                SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:output];
                dispatch_queue_t queue = dispatch_queue_create("fun.gblg.udphole.capture", DISPATCH_QUEUE_SERIAL);
                if (![stream addStreamOutput:output type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:NULL] ||
                    (audio && ![stream addStreamOutput:output type:SCStreamOutputTypeAudio sampleHandlerQueue:queue error:NULL])) {
                    uh_failure(context);
                    return;
                }
                output.stream = stream;
                [stream startCaptureWithCompletionHandler:^(NSError *err) {
                    if (err) uh_failure(output.context);
                }];
            }
        }];
        return (__bridge_retained void *)output;
    }
}

void uh_stop(void *handle) {
    @autoreleasepool {
        UHOutput *output = (__bridge_transfer UHOutput *)handle;
        @synchronized(uh_privacy_lock()) {
            [uh_active_outputs() removeObjectIdenticalTo:output];
        }
        @synchronized(output) {
            output.stopped = YES;
            [output.stream stopCaptureWithCompletionHandler:nil];
            output.stream = nil;
        }
    }
}

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>

// When a borderless always-on-top notice window is visible, macOS treats the app
// as already having visible windows and skips auto-deminiaturizing the main window
// when the user clicks the Dock icon or switches back to GDesk.
void uh_install_reopen_handler(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        [[NSNotificationCenter defaultCenter]
            addObserverForName:NSApplicationDidBecomeActiveNotification
                        object:NSApp
                         queue:[NSOperationQueue mainQueue]
                    usingBlock:^(NSNotification *note) {
            (void)note;
            BOOL has_visible_regular = NO;
            NSWindow *minimized = nil;
            for (NSWindow *win in [NSApp windows]) {
                if ((win.styleMask & NSWindowStyleMaskTitled) == 0) continue;
                if (win.isVisible && !win.isMiniaturized) {
                    has_visible_regular = YES;
                    break;
                }
                if (win.isMiniaturized && !minimized) {
                    minimized = win;
                }
            }
            if (!has_visible_regular && minimized) {
                [minimized deminiaturize:nil];
                [minimized makeKeyAndOrderFront:nil];
            }
        }];
    });
}

bool uh_accessibility(bool prompt) {
    if (!prompt) return AXIsProcessTrusted();
    return AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)@{
        (__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES
    });
}

// Keep copied mode objects alive until CoreGraphics finishes configuring the display.
bool gd_mode(uint32_t display, uint32_t width, uint32_t height, uint32_t scale,
             int32_t *original, int32_t *applied) {
    CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
    if (!current) return false;
    int32_t before = CGDisplayModeGetIODisplayModeID(current);
    CGDisplayModeRelease(current);
    bool restore = width == 0;
    if (restore && before != *applied) return false;
    CFArrayRef modes = CGDisplayCopyAllDisplayModes(display, NULL);
    if (!modes) return false;
    bool changed = false;
    for (CFIndex i = 0; i < CFArrayGetCount(modes); ++i) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
        int32_t idMode = CGDisplayModeGetIODisplayModeID(mode);
        if (restore) {
            if (idMode != *original) continue;
        } else if (CGDisplayModeGetPixelWidth(mode) != width ||
                   CGDisplayModeGetPixelHeight(mode) != height ||
                   CGDisplayModeGetWidth(mode) * scale != width * 100ULL ||
                   CGDisplayModeGetHeight(mode) * scale != height * 100ULL) continue;
        if (idMode == before) break;
        CGDisplayConfigRef config;
        if (CGBeginDisplayConfiguration(&config) != kCGErrorSuccess) break;
        if (CGConfigureDisplayWithDisplayMode(config, display, mode, NULL) != kCGErrorSuccess) {
            CGCancelDisplayConfiguration(config);
            break;
        }
        changed = CGCompleteDisplayConfiguration(config, kCGConfigureForAppOnly) == kCGErrorSuccess;
        *original = before;
        *applied = idMode;
        break;
    }
    CFRelease(modes);
    return changed;
}

static CFMachPortRef g_privacy_key_tap = NULL;
static CFRunLoopSourceRef g_privacy_key_source = NULL;

static CGEventRef uh_privacy_local_stop(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *unused) {
    (void)proxy;
    (void)unused;
    if (type == kCGEventTapDisabledByTimeout) {
        if (g_privacy_key_tap) CGEventTapEnable(g_privacy_key_tap, true);
        return event;
    }
    if (type != kCGEventKeyDown || !event) return event;
    const CGEventFlags relevant = kCGEventFlagMaskControl | kCGEventFlagMaskAlternate |
                                  kCGEventFlagMaskShift | kCGEventFlagMaskCommand;
    const CGEventFlags required = kCGEventFlagMaskControl | kCGEventFlagMaskAlternate |
                                  kCGEventFlagMaskShift;
    if ((CGEventGetFlags(event) & relevant) != required) return event;
    int64_t key = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    // Physical F12 or F11; a listen-only tap does not claim either global shortcut.
    if ((key != 111 && key != 103) || CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat)) return event;
    int64_t tag = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID) != 0) return event;
    @synchronized(uh_privacy_lock()) {
        if (g_privacy_disconnect_cb && (g_privacy_remote_tag == 0 || tag != g_privacy_remote_tag)) {
            g_privacy_disconnect_cb(g_privacy_disconnect_ctx);
        }
    }
    return event;
}

static void uh_privacy_remove_stop_observer(void) {
    if (g_privacy_key_source) {
        CFRunLoopRemoveSource(CFRunLoopGetMain(), g_privacy_key_source, kCFRunLoopCommonModes);
        CFRelease(g_privacy_key_source);
        g_privacy_key_source = NULL;
    }
    if (g_privacy_key_tap) {
        CFMachPortInvalidate(g_privacy_key_tap);
        CFRelease(g_privacy_key_tap);
        g_privacy_key_tap = NULL;
    }
}

static bool uh_privacy_install_stop_observer(void) {
    uh_privacy_remove_stop_observer();
    g_privacy_key_tap = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap,
        kCGEventTapOptionListenOnly, CGEventMaskBit(kCGEventKeyDown), uh_privacy_local_stop, NULL);
    if (!g_privacy_key_tap) return false;
    g_privacy_key_source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, g_privacy_key_tap, 0);
    if (!g_privacy_key_source) {
        uh_privacy_remove_stop_observer();
        return false;
    }
    CFRunLoopAddSource(CFRunLoopGetMain(), g_privacy_key_source, kCFRunLoopCommonModes);
    CGEventTapEnable(g_privacy_key_tap, true);
    return CGEventTapIsEnabled(g_privacy_key_tap);
}

static void uh_copy_err(char *buf, size_t len, const char *msg) {
    if (!buf || len == 0) return;
    snprintf(buf, len, "%s", msg ? msg : "");
}

static bool uh_refresh_stream_filters(NSSet<NSNumber *> *excludedIds, bool requireAllFound, char *err_buf, size_t err_len) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block bool ok = true;
    __block NSString *errMsg = nil;
    NSArray<UHOutput *> *outputs = nil;
    @synchronized(uh_privacy_lock()) {
        outputs = [uh_active_outputs() copy];
    }

    [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO
      completionHandler:^(SCShareableContent *content, NSError *error) {
        if (error || !content) {
            ok = false;
            errMsg = @"无法获取 ScreenCaptureKit 窗口列表";
            dispatch_semaphore_signal(sem);
            return;
        }
        NSArray<SCWindow *> *excluded = uh_excluded_windows(content, excludedIds);
        if (requireAllFound && excluded.count < excludedIds.count) {
            ok = false;
            errMsg = @"ScreenCaptureKit 未找到全部隐私屏窗口，已取消";
            dispatch_semaphore_signal(sem);
            return;
        }
        dispatch_group_t group = dispatch_group_create();
        for (UHOutput *out in outputs) {
            SCStream *stream = nil;
            uint32_t displayID = 0;
            @synchronized(out) {
                if (out.stopped || !out.stream) continue;
                stream = out.stream;
                displayID = out.displayID;
            }
            SCDisplay *target = nil;
            for (SCDisplay *d in content.displays) {
                if (d.displayID == displayID) { target = d; break; }
            }
            if (!target) continue;
            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:excluded];
            dispatch_group_enter(group);
            [stream updateContentFilter:filter completionHandler:^(NSError *updateErr) {
                if (updateErr) {
                    ok = false;
                    errMsg = @"更新 ScreenCaptureKit 排除过滤器失败";
                }
                dispatch_group_leave(group);
            }];
        }
        dispatch_group_notify(group, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            dispatch_semaphore_signal(sem);
        });
    }];

    if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC)) != 0) {
        uh_copy_err(err_buf, err_len, "更新 ScreenCaptureKit 过滤器超时");
        return false;
    }
    if (!ok) {
        uh_copy_err(err_buf, err_len, errMsg ? errMsg.UTF8String : "更新采集过滤器失败");
        return false;
    }
    return true;
}

static void uh_close_privacy_windows_on_main(void) {
    void (^cleanup)(void) = ^{
        uh_privacy_remove_stop_observer();
        if (g_privacy_windows) {
            for (NSWindow *win in g_privacy_windows) {
                [win orderOut:nil];
                [win close];
            }
            [g_privacy_windows removeAllObjects];
        }
    };
    if ([NSThread isMainThread]) {
        cleanup();
    } else {
        dispatch_sync(dispatch_get_main_queue(), cleanup);
    }
}

bool uh_privacy_enable(void (*on_disconnect)(void *), void *ctx, int64_t remote_tag,
                       char *err_buf, size_t err_len) {
    @autoreleasepool {
        __block NSMutableArray<NSWindow *> *created = [NSMutableArray new];
        __block NSMutableSet<NSNumber *> *ids = [NSMutableSet new];
        __block BOOL screens_ok = NO;
        __block BOOL stop_ok = NO;

        void (^createBlock)(void) = ^{
            if (g_privacy_windows) {
                for (NSWindow *win in g_privacy_windows) {
                    [win orderOut:nil];
                    [win close];
                }
                [g_privacy_windows removeAllObjects];
            } else {
                g_privacy_windows = [NSMutableArray new];
            }

            NSArray<NSScreen *> *screens = [NSScreen screens];
            if (screens.count == 0) {
                screens_ok = NO;
                return;
            }
            stop_ok = uh_privacy_install_stop_observer();
            if (!stop_ok) { uh_privacy_remove_stop_observer(); return; }
            NSColor *bgColor = [NSColor colorWithSRGBRed:15.0/255.0 green:23.0/255.0 blue:42.0/255.0 alpha:1.0];
            NSColor *cardColor = [NSColor colorWithSRGBRed:30.0/255.0 green:41.0/255.0 blue:59.0/255.0 alpha:1.0];
            NSColor *subColor = [NSColor colorWithSRGBRed:148.0/255.0 green:163.0/255.0 blue:184.0/255.0 alpha:1.0];

            for (NSScreen *screen in screens) {
                NSRect frame = screen.frame;
                NSWindow *win = [[NSWindow alloc]
                    initWithContentRect:frame
                              styleMask:NSWindowStyleMaskBorderless
                                backing:NSBackingStoreBuffered
                                  defer:NO];
                [win setFrame:frame display:NO];
                win.level = NSScreenSaverWindowLevel;
                win.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces
                    | NSWindowCollectionBehaviorFullScreenAuxiliary
                    | NSWindowCollectionBehaviorStationary
                    | NSWindowCollectionBehaviorIgnoresCycle;
                win.opaque = YES;
                win.hasShadow = NO;
                win.ignoresMouseEvents = YES;
                win.backgroundColor = bgColor;
                win.releasedWhenClosed = NO;

                NSView *root = win.contentView;
                root.wantsLayer = YES;
                root.layer.backgroundColor = bgColor.CGColor;

                CGFloat cardW = MIN(520.0, MAX(260.0, frame.size.width - 48.0));
                CGFloat cardH = 220.0;
                NSView *card = [[NSView alloc] initWithFrame:NSMakeRect(
                    (frame.size.width - cardW) / 2.0,
                    (frame.size.height - cardH) / 2.0 - 10.0,
                    cardW,
                    cardH)];
                card.wantsLayer = YES;
                card.layer.backgroundColor = cardColor.CGColor;
                card.layer.cornerRadius = 16.0;
                [root addSubview:card];

                NSTextField *title = [NSTextField labelWithString:@"正在远程控制"];
                title.font = [NSFont boldSystemFontOfSize:30.0];
                title.textColor = [NSColor whiteColor];
                title.alignment = NSTextAlignmentCenter;
                title.frame = NSMakeRect(20.0, cardH - 86.0, cardW - 40.0, 44.0);
                [card addSubview:title];

                NSTextField *sub = [NSTextField labelWithString:@"隐私屏已开启 · 断开远程后本地桌面将立即恢复"];
                sub.font = [NSFont systemFontOfSize:15.0];
                sub.textColor = subColor;
                sub.alignment = NSTextAlignmentCenter;
                sub.frame = NSMakeRect(20.0, cardH - 126.0, cardW - 40.0, 32.0);
                [card addSubview:sub];

                NSTextField *stop = [NSTextField labelWithString:@"本机结束远程并锁屏：⌃⌥⇧F12（备用 ⌃⌥⇧F11）"];
                stop.toolTip = @"如果键盘默认使用媒体键，请同时按 Fn。";
                stop.font = [NSFont boldSystemFontOfSize:15.0];
                stop.textColor = [NSColor whiteColor];
                stop.alignment = NSTextAlignmentCenter;
                stop.frame = NSMakeRect(12.0, 31.0, cardW - 24.0, 32.0);
                [card addSubview:stop];

                // Start invisible so ScreenCaptureKit can exclude the window before it becomes visible.
                win.alphaValue = 0.0;
                [win orderFrontRegardless];
                [created addObject:win];
                [ids addObject:@(win.windowNumber)];
            }


            [g_privacy_windows addObjectsFromArray:created];
            screens_ok = YES;
        };

        if ([NSThread isMainThread]) {
            createBlock();
        } else {
            dispatch_sync(dispatch_get_main_queue(), createBlock);
        }

        if (!stop_ok) {
            uh_copy_err(err_buf, err_len, "无法启用本机退出快捷键：请检查 GDesk 的输入监控权限和显示器状态");
            return false;
        }
        if (!screens_ok || created.count == 0) {
            uh_copy_err(err_buf, err_len, "未检测到可用显示器");
            return false;
        }

        @synchronized(uh_privacy_lock()) {
            g_privacy_disconnect_cb = on_disconnect;
            g_privacy_disconnect_ctx = ctx;
            g_privacy_remote_tag = remote_tag;
            [uh_privacy_window_ids() setSet:ids];
        }

        if (!uh_refresh_stream_filters(ids, true, err_buf, err_len)) {
            @synchronized(uh_privacy_lock()) {
                [uh_privacy_window_ids() removeAllObjects];
                g_privacy_disconnect_cb = NULL;
                g_privacy_disconnect_ctx = NULL;
            }
            uh_close_privacy_windows_on_main();
            return false;
        }

        void (^revealBlock)(void) = ^{
            for (NSWindow *win in created) {
                win.alphaValue = 1.0;
            }
        };
        if ([NSThread isMainThread]) {
            revealBlock();
        } else {
            dispatch_sync(dispatch_get_main_queue(), revealBlock);
        }
        return true;
    }
}

void uh_privacy_disable(void) {
    @autoreleasepool {
        @synchronized(uh_privacy_lock()) {
            [uh_privacy_window_ids() removeAllObjects];
            g_privacy_disconnect_cb = NULL;
            g_privacy_disconnect_ctx = NULL;
        }
        uh_close_privacy_windows_on_main();
        uh_refresh_stream_filters([NSSet set], false, NULL, 0);
    }
}

bool uh_lock_screen(void) {
    @autoreleasepool {
        void *handle = dlopen("/System/Library/PrivateFrameworks/login.framework/Versions/Current/login", RTLD_LAZY);
        if (handle) {
            typedef void (*SACLockScreenImmediateFn)(void);
            SACLockScreenImmediateFn fn = (SACLockScreenImmediateFn)dlsym(handle, "SACLockScreenImmediate");
            if (fn) {
                fn();
                dlclose(handle);
                return true;
            }
            dlclose(handle);
        }
        NSTask *task = [NSTask new];
        task.executableURL = [NSURL fileURLWithPath:@"/System/Library/CoreServices/Menu Extras/User.menu/Contents/Resources/CGSession"];
        task.arguments = @[@"-suspend"];
        NSError *err = nil;
        if ([task launchAndReturnError:&err]) {
            return true;
        }
        return false;
    }
}
