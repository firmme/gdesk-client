#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#import <ApplicationServices/ApplicationServices.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <libproc.h>
#import <CoreGraphics/CGSession.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <math.h>
#include <unistd.h>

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

uint8_t uh_app_desktop_state(void) {
    @autoreleasepool {
        NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
        NSNumber *login = session[(__bridge NSString *)kCGSessionLoginDoneKey];
        NSNumber *uid = session[(__bridge NSString *)kCGSessionUserIDKey];
        if (![uid isKindOfClass:[NSNumber class]] || uid.unsignedIntValue != getuid() ||
            uid.unsignedIntValue == 0) {
            return 0;
        }
        // WindowServer includes this property when the user session is locked.
        NSNumber *locked = session[@"CGSSessionScreenIsLocked"];
        if (locked && ![locked isKindOfClass:[NSNumber class]]) return 0;
        if (locked.boolValue) return 2;
        if (![login isKindOfClass:[NSNumber class]] || !login.boolValue) return 0;
        NSNumber *console = session[(__bridge NSString *)kCGSessionOnConsoleKey];
        return [console isKindOfClass:[NSNumber class]] && console.boolValue ? 1 : 0;
    }
}

// Dock auto-hide is a per-user system preference, not a per-display API.
// Use the same native keyboard shortcut as the user, without restarting Dock
// or writing unrelated preferences. The Rust lease journals the old value.
int32_t gd_dock_autohide(void) {
    @autoreleasepool {
        CFStringRef domain=CFSTR("com.apple.dock");
        if (!CFPreferencesAppSynchronize(domain)) return -1;
        CFPropertyListRef value=CFPreferencesCopyAppValue(CFSTR("autohide"),domain);
        if (!value) return 0; // macOS default: Dock stays visible.
        int32_t mode=-1;
        if (CFGetTypeID(value)==CFBooleanGetTypeID()) mode=CFBooleanGetValue(value)?1:0;
        else if (CFGetTypeID(value)==CFNumberGetTypeID()) {
            int v=0;
            if (CFNumberGetValue(value,kCFNumberIntType,&v) && (v==0||v==1)) mode=v;
        }
        CFRelease(value);
        return mode;
    }
}

// Coalesce workspace and display wake events. The observer never captures
// pixels or changes TCC: the next GUI tick checks login, grant and display.
extern void gd_screen_check_did_wake(void);
void gd_install_screen_check_observers(void) {
    NSNotificationCenter *nc = [NSWorkspace sharedWorkspace].notificationCenter;
    for (NSNotificationName name in @[NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidWakeNotification]) {
        [nc addObserverForName:name object:nil queue:nil usingBlock:^(NSNotification *note) {
            (void)note; gd_screen_check_did_wake();
        }];
    }
}

void uh_release_power(uint32_t id) {
    IOPMAssertionRelease(id);
}

// The output owns the Rust context until the final pending callback returns.
// Screen and audio samples share a serial queue.
extern void uh_frame(void *, const uint8_t *, size_t, const uint8_t *, size_t);
extern void uh_audio(void *, const float *, const float *, size_t);
extern void uh_failure(void *);
extern void uh_permission_failure(void *);

static void uh_capture_error(void *context, NSError *error) {
    NSError *cause = error;
    for (int i = 0; cause && i < 4; i++) {
        if ([cause.domain isEqualToString:SCStreamErrorDomain] &&
            (cause.code == SCStreamErrorUserDeclined || cause.code == SCStreamErrorMissingEntitlements)) {
            uh_permission_failure(context);
            return;
        }
        cause = cause.userInfo[NSUnderlyingErrorKey];
    }
    if (error) NSLog(@"GDesk ScreenCaptureKit: %@ (%ld)", error.domain, (long)error.code);
    uh_failure(context);
}
extern void uh_release(void *);

@interface UHOutput : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic) void *context;
@property(nonatomic) uint32_t displayID;
@property(nonatomic) size_t width, height;
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic) BOOL stopped;
@property(nonatomic) BOOL windowOnly;
@property(nonatomic) BOOL permissionProbe;
@property(atomic) BOOL windowInvalid;
@property(nonatomic, strong) dispatch_source_t windowWatch;
- (void)invalidateWindow;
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
static void (*g_privacy_loss_cb)(void *) = NULL;
// Timer and generation are main-queue-only, as are the overlay windows.
static dispatch_source_t g_privacy_watch = nil;
static uint64_t g_privacy_watch_generation = 0;
static NSSet<NSNumber *> *g_privacy_display_ids = nil;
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

// App virtual-display changes keep the original privacy guard and covers.
static bool uh_privacy_cover_verified_on_main(void);

static bool uh_privacy_active(void) {
    @synchronized(uh_privacy_lock()) { return uh_privacy_window_ids().count != 0; }
}

static bool uh_privacy_layout_verified(void) {
    if (!uh_privacy_active()) return true;
    __block bool verified = false;
    void (^verify)(void) = ^{ verified = uh_privacy_cover_verified_on_main(); };
    if ([NSThread isMainThread]) verify();
    else {
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{ verify(); dispatch_semaphore_signal(done); });
        // A GUI shutdown must not strand an app-layout worker.
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)) != 0)
            return false;
    }
    return verified;
}

#include "virtual_display.h"

@implementation UHOutput
- (void)dealloc { uh_release(_context); }

- (void)invalidateWindow {
    self.windowInvalid = YES;
    uh_failure(self.context);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    @synchronized(self) { if (!self.stopped) uh_capture_error(_context, error); }
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    if (!CMSampleBufferDataIsReady(sample)) return;
    if ((_windowOnly || _permissionProbe) && (self.windowInvalid || type != SCStreamOutputTypeScreen)) return;
    // SCK also reports idle, blank and suspended buffers for full displays,
    // especially around display sleep and the lock screen. They are not
    // complete images and must not prime a new video generation.
    if (type == SCStreamOutputTypeScreen) {
        CFArrayRef array = CMSampleBufferGetSampleAttachmentsArray(sample, false);
        if (!array || CFArrayGetCount(array) == 0) return;
        NSDictionary *attachment = (__bridge NSDictionary *)CFArrayGetValueAtIndex(array, 0);
        NSNumber *status = attachment[SCStreamFrameInfoStatus];
        if (!status) return;
        if (status.integerValue == SCFrameStatusStopped || status.integerValue == SCFrameStatusSuspended) {
            if (_windowOnly) [self invalidateWindow];
            return;
        }
        if (status.integerValue != SCFrameStatusComplete) return;
    }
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

static void uh_start_with_content(UHOutput *output, uint32_t display, size_t width, size_t height,
                                  int fps, bool cursor, bool audio,
                                  SCShareableContent *snapshot, NSError *snapErr, int attempt) {
    @synchronized(output) {
        if (output.stopped) return;
        SCDisplay *target = nil;
        for (SCDisplay *d in snapshot.displays) {
            if (d.displayID == display) target = d;
        }
        if (!snapErr && !target && attempt == 0) {
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO
                completionHandler:^(SCShareableContent *content, NSError *error) {
                    uh_start_with_content(output, display, width, height, fps, cursor, audio, content, error, 1);
                }];
            return;
        }
        if (snapErr || !target) { uh_capture_error(output.context, snapErr); return; }
        NSSet<NSNumber *> *excludedIds = nil;
        @synchronized(uh_privacy_lock()) {
            excludedIds = [uh_privacy_window_ids() copy];
        }
        NSArray<SCWindow *> *excluded = uh_excluded_windows(snapshot, excludedIds);
        // A restart (audio, bitrate or display change) can receive a
        // snapshot from before the overlay was created. Retry briefly
        // instead of immediately failing capture with a partial exclusion.
        if (excluded.count != excludedIds.count) {
            if (attempt < 5) {
                dispatch_after(
                    dispatch_time(DISPATCH_TIME_NOW, 50 * NSEC_PER_MSEC),
                    dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0),
                    ^{
                        @synchronized(output) {
                            if (output.stopped) return;
                        }
                        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                                   onScreenWindowsOnly:NO
                          completionHandler:^(SCShareableContent *retryContent, NSError *retryErr) {
                            uh_start_with_content(output, display, width, height, fps, cursor, audio,
                                                  retryContent, retryErr, attempt + 1);
                        }];
                    });
                return;
            }
            uh_failure(output.context);
            return;
        }
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:excluded];
        SCStreamConfiguration *cfg = [SCStreamConfiguration new];
        cfg.width = width;
        cfg.height = height;
        cfg.scalesToFit = YES;
        cfg.preservesAspectRatio = NO;
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        cfg.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
        cfg.minimumFrameInterval = CMTimeMake(1, fps);
        cfg.queueDepth = 3;
        cfg.showsCursor = cursor;
        cfg.capturesAudio = audio;
        cfg.excludesCurrentProcessAudio = YES;
        cfg.sampleRate = 48000;
        cfg.channelCount = 2;
        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:output];
        dispatch_queue_t queue = dispatch_queue_create("fun.gblg.udphole.capture", DISPATCH_QUEUE_SERIAL);
        NSError *outputError = nil;
        if (![stream addStreamOutput:output type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:&outputError] ||
            (audio && ![stream addStreamOutput:output type:SCStreamOutputTypeAudio sampleHandlerQueue:queue error:&outputError])) {
            uh_capture_error(output.context, outputError);
            return;
        }
        output.stream = stream;
        [stream startCaptureWithCompletionHandler:^(NSError *err) {
            if (err) { @synchronized(output) { if (!output.stopped) uh_capture_error(output.context, err); } }
        }];
    }
}

void *uh_start(void *context, uint32_t display, size_t width, size_t height,
               int fps, bool cursor, bool audio, bool permissionProbe) {
    @autoreleasepool {
        UHOutput *output = [UHOutput new];
        output.context = context;
        output.permissionProbe = permissionProbe;
        output.displayID = display;
        output.width = width;
        output.height = height;
        @synchronized(uh_privacy_lock()) {
            [uh_active_outputs() addObject:output];
        }
        // Full-display capture needs the display and privacy overlay IDs,
        // not a list of every hidden/minimized window. A missing required
        // exclusion still retries the complete snapshot in the helper.
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
          completionHandler:^(SCShareableContent *content, NSError *error) {
            uh_start_with_content(output, display, width, height, fps, cursor, audio, content, error, 0);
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
        SCStream *stream = nil;
        @synchronized(output) {
            output.stopped = YES;
            if (output.windowOnly) {
                output.windowInvalid = YES;
                if (output.windowWatch) dispatch_source_cancel(output.windowWatch);
                output.windowWatch = nil;
            }
            stream = output.stream;
            output.stream = nil;
        }
        if (stream) {
            if ([NSThread isMainThread]) {
                [stream stopCaptureWithCompletionHandler:nil];
            } else {
                // Wait briefly so an immediate restart on the same display does
                // not collide with a still-stopping ScreenCaptureKit session.
                dispatch_semaphore_t done = dispatch_semaphore_create(0);
                [stream stopCaptureWithCompletionHandler:^(NSError *err) {
                    (void)err;
                    dispatch_semaphore_signal(done);
                }];
                dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 300 * NSEC_PER_MSEC));
            }
        }
    }
}

static id uh_input_ax(AXUIElementRef el, CFStringRef key);
static id gd_window_element(CGWindowID wid, pid_t pid, CGRect *frame);

static BOOL uh_app_window_eligible(SCWindow *w) {
    SCRunningApplication *app = w.owningApplication;
    CGRect r = w.frame;
    return w.windowID != kCGNullWindowID && w.onScreen && w.windowLayer == 0 &&
           app.processID > 0 && app.processID != getpid() && app.bundleIdentifier.length > 0 &&
           !CGRectIsInfinite(r) && !CGRectIsNull(r) &&
           r.size.width >= 32 && r.size.width <= 16384 &&
           r.size.height >= 32 && r.size.height <= 16384;
}

// Called on a blocking worker. A timed-out caller owns no memory the SCK reply can access.
CFTypeRef uh_app_windows(CGWindowID target) {
    @autoreleasepool {
        if (target) {
            // WindowServer can answer for one window without rebuilding the
            // complete SCK catalog. Capture revalidates the SCWindow and PID.
            NSArray *rows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, target));
            NSDictionary *row = rows.firstObject;
            pid_t pid = [row[(__bridge NSString *)kCGWindowOwnerPID] intValue];
            CGRect frame;
            if (pid > 0 && pid != getpid() &&
                [row[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] == target &&
                [row[(__bridge NSString *)kCGWindowLayer] intValue] == 0 &&
                [row[(__bridge NSString *)kCGWindowSharingState] intValue] != kCGWindowSharingNone &&
                [row[(__bridge NSString *)kCGWindowIsOnscreen] boolValue] &&
                CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)row[(__bridge NSString *)kCGWindowBounds], &frame) &&
                frame.size.width >= 32 && frame.size.height >= 32 &&
                frame.size.width <= 16384 && frame.size.height <= 16384) {
                NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
                if (app.bundleIdentifier.length) {
                    NSString *title = row[(__bridge NSString *)kCGWindowName];
                    NSDictionary *entry = @{@"id": @(target), @"pid": @(pid),
                        @"title": title.length ? title : (app.localizedName ?: @"Untitled window"),
                        @"width": @((uint32_t)frame.size.width), @"height": @((uint32_t)frame.size.height)};
                    return CFBridgingRetain([NSJSONSerialization dataWithJSONObject:@[entry] options:0 error:NULL]);
                }
            }
        }
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block NSData *json = nil;
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
            completionHandler:^(SCShareableContent *content, NSError *error) {
            if (!error && content) {
                NSMutableArray *windows = [NSMutableArray array];
                for (SCWindow *w in content.windows) {
                    if (target && w.windowID != target) continue;
                    CGRect frame = w.frame;
                    if (!uh_app_window_eligible(w)) {
                        if (w.onScreen || w.windowLayer != 0 || !w.windowID ||
                            w.owningApplication.processID <= 0 || w.owningApplication.processID == getpid() ||
                            !w.owningApplication.bundleIdentifier.length) continue;
                        id element = gd_window_element(w.windowID, w.owningApplication.processID, &frame);
                        if (!element || ![uh_input_ax((__bridge AXUIElementRef)element, kAXMinimizedAttribute) boolValue]) continue;
                    }
                    NSString *name = w.owningApplication.applicationName;
                    NSString *title = w.title;
                    NSString *label = title.length ? title : (name.length ? name : @"Untitled window");
                    if (name.length && ![label localizedCaseInsensitiveContainsString:name])
                        label = [NSString stringWithFormat:@"%@ · %@", name, label];
                    [windows addObject:@{@"id": @(w.windowID), @"pid": @(w.owningApplication.processID),
                        @"title": label, @"width": @((uint32_t)frame.size.width),
                        @"height": @((uint32_t)frame.size.height)}];
                    if (windows.count >= 128) break;
                }
                json = [NSJSONSerialization dataWithJSONObject:windows options:0 error:NULL];
            }
            dispatch_semaphore_signal(sem);
        }];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC)) != 0) return NULL;
        return json ? CFBridgingRetain(json) : NULL;
    }
}

const uint8_t *uh_app_window_json(CFTypeRef json, size_t *len) {
    if (!json) return NULL;
    NSData *data = (__bridge NSData *)json;
    *len = data.length;
    return data.bytes;
}

void uh_app_window_json_release(CFTypeRef json) {
    if (json) CFRelease(json);
}

// Include off-screen windows: minimized is not the same as closed.
int32_t uh_app_window_presence(CGWindowID wid, pid_t pid) {
    @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid));
        if (!windows) return -1;
        for (NSDictionary *w in windows) {
            if ([w[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] == wid &&
                [w[(__bridge NSString *)kCGWindowOwnerPID] intValue] == pid) return 1;
        }
        return 0;
    }
}

static BOOL uh_window_still_valid(CGWindowID target, pid_t owner, CGSize initial) {
    CFArrayRef native = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, target);
    if (!native) return NO;
    NSArray *windows = CFBridgingRelease(native);
    for (NSDictionary *window in windows) {
        if ([window[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] != target) continue;
        NSDictionary *bounds = window[(__bridge NSString *)kCGWindowBounds];
        if (![bounds isKindOfClass:[NSDictionary class]]) return NO;
        CGRect rect;
        return [window[(__bridge NSString *)kCGWindowOwnerPID] intValue] == owner &&
               [window[(__bridge NSString *)kCGWindowIsOnscreen] boolValue] &&
               [window[(__bridge NSString *)kCGWindowSharingState] intValue] != kCGWindowSharingNone &&
               CGRectMakeWithDictionaryRepresentation(
                   (__bridge CFDictionaryRef)bounds, &rect) &&
               fabs(rect.size.width - initial.width) <= 1 && fabs(rect.size.height - initial.height) <= 1;
    }
    return NO;
}

// Bind all events, including cleanup, to the original process, not a reused PID.
uint64_t uh_app_process_start(int32_t pid) {
    struct proc_bsdinfo info = {0};
    if (pid <= 0 || pid == getpid() ||
        proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != sizeof(info)) return 0;
    return info.pbi_start_tvsec * UINT64_C(1000000) + info.pbi_start_tvusec;
}

static bool uh_input_rect(NSDictionary *w, CGRect *r) {
    id bounds = w[(__bridge NSString *)kCGWindowBounds];
    return [bounds isKindOfClass:[NSDictionary class]] &&
           CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, r) &&
           !CGRectIsNull(*r) && !CGRectIsInfinite(*r) && !CGRectIsEmpty(*r);
}

static bool uh_input_same_rect(CGRect a, CGRect b) {
    return fabs(a.origin.x - b.origin.x) <= 1 && fabs(a.origin.y - b.origin.y) <= 1 &&
           fabs(a.size.width - b.size.width) <= 1 && fabs(a.size.height - b.size.height) <= 1;
}

static id uh_input_ax(AXUIElementRef el, CFStringRef key) {
    CFTypeRef v = NULL;
    AXError status = AXUIElementCopyAttributeValue(el, key, &v);
    id result = v ? CFBridgingRelease(v) : nil;
    return status == kAXErrorSuccess ? result : nil;
}

static bool uh_input_ax_type(id v) {
    return v && CFGetTypeID((__bridge CFTypeRef)v) == AXUIElementGetTypeID();
}

// Bind AX changes to one unambiguous on-screen WindowServer rectangle. An
// application can expose multiple document windows with identical bounds.
static bool uh_layout_rect(CGWindowID wid, pid_t pid, CGRect *rect) {
    // Layout addresses an exact WindowServer ID and verifies its owner. Two
    // stacked browser/document windows can legitimately share all four bounds.
    // Geometry-only AX lookup still separately rejects ambiguous matches.
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid));
    NSDictionary *w = windows.firstObject;
    return w && [w[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] == wid &&
        [w[(__bridge NSString *)kCGWindowOwnerPID] intValue] == pid &&
        [w[(__bridge NSString *)kCGWindowIsOnscreen] boolValue] &&
        [w[(__bridge NSString *)kCGWindowLayer] intValue] == 0 &&
        [w[(__bridge NSString *)kCGWindowSharingState] intValue] != kCGWindowSharingNone &&
        uh_input_rect(w, rect);
}

static bool uh_ax_rect(AXUIElementRef element, CGRect *rect) {
    id pos = uh_input_ax(element, kAXPositionAttribute);
    id size = uh_input_ax(element, kAXSizeAttribute);
    return pos && size && CFGetTypeID((__bridge CFTypeRef)pos) == AXValueGetTypeID() &&
           CFGetTypeID((__bridge CFTypeRef)size) == AXValueGetTypeID() &&
           AXValueGetValue((__bridge AXValueRef)pos, kAXValueCGPointType, &rect->origin) &&
           AXValueGetValue((__bridge AXValueRef)size, kAXValueCGSizeType, &rect->size);
}

static id uh_layout_match(AXUIElementRef app, CGRect frame) {
    NSArray *windows = uh_input_ax(app, kAXWindowsAttribute);
    if (![windows isKindOfClass:NSArray.class]) return nil;
    id match = nil;
    for (id item in windows) {
        if (!uh_input_ax_type(item)) continue;
        AXUIElementRef window = (__bridge AXUIElementRef)item;
        CGRect r;
        if (!uh_ax_rect(window, &r) || !uh_input_same_rect(frame, r)) continue;
        if (match) return nil;
        match = item;
    }
    return match;
}

// Resolve a specific WindowServer ID, including minimized documents. A
// geometry-only fallback is permitted only for one unambiguous AX match.
// Keep a small cache of previously verified AX window handles. Creating
// or retargeting a virtual display can temporarily invalidate AXWindows,
// although an already-resolved document is still accessible. Bind every
// cached handle to the original process lifetime and exact WindowServer ID.
static NSMutableDictionary<NSString *,id> *gd_layout_window_cache(void) {
    static NSMutableDictionary<NSString *,id> *cache;
    static dispatch_once_t once;
    dispatch_once(&once, ^{cache=[NSMutableDictionary new];});
    return cache;
}
static NSString *gd_layout_window_key(CGWindowID wid,pid_t pid,uint64_t started){
    return [NSString stringWithFormat:@"%d:%llu:%u",pid,(unsigned long long)started,wid];
}
static id gd_layout_remember_window(NSString *key,id window){
    if(!key || !window)return window;
    NSMutableDictionary *cache=gd_layout_window_cache();
    @synchronized(cache){
        if(cache.count>=96 && !cache[key]){NSString *old=cache.allKeys.firstObject;if(old)[cache removeObjectForKey:old];}
        cache[key]=window;
    }
    return window;
}

static id gd_window_element(CGWindowID wid, pid_t pid, CGRect *frame) {
    bool trace=getenv("GDESK_LAYOUT_TRACE")!=NULL;
    if (!AXIsProcessTrusted() || uh_app_desktop_state() != 1) {if(trace)fprintf(stderr,"AX lookup blocked by permission/desktop\n");return nil;}
    NSArray *info = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid));
    NSDictionary *row = info.firstObject;
    if ([row[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] != wid ||
        [row[(__bridge NSString *)kCGWindowOwnerPID] intValue] != pid ||
        [row[(__bridge NSString *)kCGWindowLayer] intValue] != 0 ||
        !uh_input_rect(row, frame)) {if(trace)fprintf(stderr,"AX lookup: CG exact window unavailable id=%u pid=%d\n",wid,pid);return nil;}
    uint64_t started=uh_app_process_start(pid);
    if(!started)return nil;
    NSString *key=gd_layout_window_key(wid,pid,started);
    typedef AXError (*WindowNumber)(AXUIElementRef, CGWindowID *);
    WindowNumber number = (WindowNumber)dlsym(RTLD_DEFAULT, "_AXUIElementGetWindow");
    NSMutableDictionary *cache=gd_layout_window_cache();
    id cached=nil;
    @synchronized(cache){cached=cache[key];}
    if(uh_input_ax_type(cached)){
        AXUIElementRef win=(__bridge AXUIElementRef)cached;
        AXUIElementSetMessagingTimeout(win,0.25f);
        CGWindowID current=0;CGRect r;
        AXError result=number?number(win,&current):kAXErrorNotImplemented;
        if(uh_ax_rect(win,&r) && uh_app_process_start(pid)==started &&
           ((result==kAXErrorSuccess && current==wid) ||
             ((result!=kAXErrorSuccess || !current || uh_app_window_presence(current,pid)==0) &&
             uh_input_same_rect(*frame,r)))){
            *frame=r;return cached;
        }
        @synchronized(cache){[cache removeObjectForKey:key];}
    }
    id owner = CFBridgingRelease(AXUIElementCreateApplication(pid));
    if (!owner) return nil;
    AXUIElementRef app = (__bridge AXUIElementRef)owner;
    AXUIElementSetMessagingTimeout(app, 0.25f);
    if (!number) return gd_layout_remember_window(key,uh_layout_match(app,*frame));
    // The foreground/main window often remains accessible while AXWindows
    // is temporarily missing after the display topology changes. Prefer it
    // only when its WindowServer ID matches the exact selected document.
    const CFStringRef quickKeys[]={kAXFocusedWindowAttribute,kAXMainWindowAttribute};
    for(int i=0;i<2;i++){
        id item=uh_input_ax(app,quickKeys[i]);
        if(!uh_input_ax_type(item))continue;
        AXUIElementRef win=(__bridge AXUIElementRef)item;CGWindowID current=0;
        if(number(win,&current)==kAXErrorSuccess && current==wid && uh_ax_rect(win,frame))return gd_layout_remember_window(key,item);
    }
    NSArray *windows = uh_input_ax(app, kAXWindowsAttribute);
    if (![windows isKindOfClass:NSArray.class]) {if(trace)fprintf(stderr,"AX lookup: no AXWindows id=%u pid=%d\n",wid,pid);return nil;}
    for (id item in windows) {
        if (!uh_input_ax_type(item)) continue;
        AXUIElementRef window = (__bridge AXUIElementRef)item;
        CGWindowID current = 0;
        if (number(window, &current) == kAXErrorSuccess && current == wid &&
            uh_ax_rect(window, frame)) return gd_layout_remember_window(key,item);
    }
    // AX window IDs can briefly be absent or stale during WindowServer
    // topology changes. The selected CG ID/owner was verified above.
    // Accept a geometry match only if unique across ALL AX windows and the
    // candidate's reported different ID does not identify any live window.
    id fallback=nil;
    int geometryMatches=0;
    CGRect candidateRect=CGRectNull;
    for (id item in windows) {
        if (!uh_input_ax_type(item))continue;
        AXUIElementRef window=(__bridge AXUIElementRef)item;
        CGRect r;
        if (!uh_ax_rect(window,&r) || !uh_input_same_rect(*frame,r))continue;
        geometryMatches++;
        CGWindowID current=0;
        AXError status=number(window,&current);
        if (status!=kAXErrorSuccess || !current ||
            (current!=wid && uh_app_window_presence(current,pid)==0)) {
            fallback=item;candidateRect=r;
        }
    }
    if(geometryMatches==1 && fallback){*frame=candidateRect;return gd_layout_remember_window(key,fallback);}
    if(trace)fprintf(stderr,"AX lookup miss selected id=%u, count=%lu, geometry matches=%d\n",wid,(unsigned long)windows.count,geometryMatches);
    return nil;
}

bool gd_window_snapshot(CGWindowID wid, pid_t pid, uint64_t started, CGRect *original,
                        uint32_t *display, bool *minimized) {
    @autoreleasepool {
        if (!started || uh_app_process_start(pid) != started) return false;
        id element = gd_window_element(wid, pid, original);
        if (!element) return false;
        *minimized = [uh_input_ax((__bridge AXUIElementRef)element, kAXMinimizedAttribute) boolValue];
        uint32_t count = 0;
        if (CGGetDisplaysWithRect(*original, 1, display, &count) != kCGErrorSuccess || !count)
            *display = CGMainDisplayID();
        return true;
    }
}

typedef struct {
    CGRect original, applied;
    bool changed, detached;
} UHAppLayout;

// WindowServer can apply a move/resize after the AX call returns. Accept
// late geometry only during this one owned layout transaction and never
// take control of a window moved off an established virtual display.
bool gd_layout_reconcile_pending(CGDirectDisplayID display, CGWindowID wid, pid_t pid,
                                 uint64_t started, UHAppLayout *layout, bool initial) {
    @autoreleasepool {
        if (!started || uh_app_process_start(pid) != started || !gd_extended(display)) return false;
        if (!layout->changed) return !layout->detached;
        CGRect cg, ax;
        if (!uh_layout_rect(wid,pid,&cg)) return false;
        bool owned = CGRectIntersectsRect(CGDisplayBounds(display),cg);
        if (!owned && !(initial && CGRectIntersectsRect(layout->original,cg))) return false;
        id element=gd_window_element(wid,pid,&ax);
        if (!element || uh_app_process_start(pid)!=started) return false;
        layout->applied=ax;
        layout->detached=false;
        return true;
    }
}

bool gd_layout_virtual_resize(void *display_handle, CGDirectDisplayID display,
                              CGWindowID wid, pid_t pid, uint64_t started, UHAppLayout *layout,
                              uint32_t width, uint32_t height, uint32_t dpi) {
    CGRect before, after;
    if (!layout->changed || layout->detached || !started || uh_app_process_start(pid) != started ||
        !uh_layout_rect(wid, pid, &before) ||
        !CGRectIntersectsRect(CGDisplayBounds(display), before)) return false;
    // Synchronize the AX rectangle instead of comparing it to CG bounds (the
    // two include different decorations on some real application windows).
    CGRect ax;
    if (!gd_window_element(wid,pid,&ax)) return false;
    layout->applied=ax;
    bool resized = gd_virtual_resize(display_handle, display, width, height, dpi);
    // A display mode becomes visible before AppKit finishes clamping the
    // window. Wait for the new frame before checking for manual moves.
    if (resized) {
        CGRect last = before;
        int stable = 0;
        for (int i = 0; i < 15; i++) {
            usleep(20000);
            if (!uh_layout_rect(wid, pid, &after)) break;
            stable = uh_input_same_rect(last, after) ? stable + 1 : 0;
            last = after;
            if (stable >= 3 && i >= 5) break;
        }
    }
    // WindowServer may clamp the owned window as its display changes mode.
    // Refresh only the last applied rect, never the pre-session original.
    if (uh_app_desktop_state() == 1 && uh_app_process_start(pid) == started &&
        uh_layout_rect(wid, pid, &after) && CGRectIntersectsRect(CGDisplayBounds(display), after)) {
        CGRect axAfter;
        layout->applied = gd_window_element(wid,pid,&axAfter) ? axAfter : after;
        return resized;
    }
    return false;
}

static CGRect uh_virtual_work_area(CGDirectDisplayID display) {
    CGRect area = CGDisplayBounds(display);
    // AX clamps a titled window below the menu bar even when AppKit
    // cannot answer during startup. Leave room in the fallback as well.
    CGRect fallback = area;
    fallback.origin.y += 24;
    fallback.size.height -= 24;
    __block CGRect result = fallback;
    void (^readScreen)(void) = ^{
        for (NSScreen *screen in NSScreen.screens) {
            if ([screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue] != display) continue;
            NSRect full = screen.frame;
            // AppKit may still be reporting the previous mode of this
            // display. Never mix its work area with new CG coordinates.
            if (!CGSizeEqualToSize(full.size, area.size)) continue;
            NSRect visible = screen.visibleFrame;
            // AppKit uses bottom-left origins; AX and CG use top-left.
            CGRect work = CGRectMake(area.origin.x + NSMinX(visible) - NSMinX(full),
                                     area.origin.y + NSMaxY(full) - NSMaxY(visible),
                                     NSWidth(visible), NSHeight(visible));
            work = CGRectIntersection(area, work);
            if (!CGRectIsEmpty(work)) result = work;
            break;
        }
    };
    if (NSThread.isMainThread) readScreen();
    else {
        // The main run loop may be waiting for this worker during teardown.
        // Never block capture indefinitely on AppKit.
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{
            readScreen();
            dispatch_semaphore_signal(done);
        });
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 12 * NSEC_PER_MSEC)))
            return fallback;
    }
    return result;
}

bool gd_window_restore(CGWindowID wid, pid_t pid, uint64_t started, const CGRect *saved,
                       uint32_t display, bool minimized) {
    @autoreleasepool {
        int presence=uh_app_window_presence(wid,pid);
        uint64_t live=uh_app_process_start(pid);
        if (presence==0 || (live && live!=started)) return true;
        if (!live || !started || live!=started) return false;
        CGRect frame, wanted = *saved;
        id element = gd_window_element(wid,pid,&frame);
        if (!element || uh_app_process_start(pid) != started) return false;
        AXUIElementRef window = (__bridge AXUIElementRef)element;
        if (!CGDisplayIsActive(display) || !CGRectIntersectsRect(wanted, CGDisplayBounds(display))) {
            CGRect area = uh_virtual_work_area(CGMainDisplayID());
            wanted.size.width = MIN(wanted.size.width,area.size.width);
            wanted.size.height = MIN(wanted.size.height,area.size.height);
            wanted.origin = CGPointMake(CGRectGetMidX(area)-wanted.size.width/2, CGRectGetMidY(area)-wanted.size.height/2);
        }
        bool wasMinimized = [uh_input_ax(window,kAXMinimizedAttribute) boolValue];
        if (wasMinimized && (!minimized || !uh_input_same_rect(frame,wanted)))
            AXUIElementSetAttributeValue(window,kAXMinimizedAttribute,kCFBooleanFalse);
        for (int attempt=0; attempt<16 && !uh_input_same_rect(frame,wanted); attempt++) {
            if (uh_app_process_start(pid) != started || uh_app_desktop_state()!=1) return false;
            id size = CFBridgingRelease(AXValueCreate(kAXValueCGSizeType,&wanted.size));
            id pos = CFBridgingRelease(AXValueCreate(kAXValueCGPointType,&wanted.origin));
            if (!size || !pos) return false;
            AXUIElementSetAttributeValue(window,kAXPositionAttribute,(__bridge CFTypeRef)pos);
            AXUIElementSetAttributeValue(window,kAXSizeAttribute,(__bridge CFTypeRef)size);
            AXUIElementSetAttributeValue(window,kAXPositionAttribute,(__bridge CFTypeRef)pos);
            usleep(25000);
            if (!uh_ax_rect(window,&frame)) return false;
        }
        if (minimized && ![uh_input_ax(window,kAXMinimizedAttribute) boolValue] &&
            AXUIElementSetAttributeValue(window,kAXMinimizedAttribute,kCFBooleanTrue) != kAXErrorSuccess) return false;
        return uh_input_same_rect(frame,wanted);
    }
}

// A window may be moved back correctly while AppKit snaps its final
// size/position (for example a maximized Chrome or a fixed-width document).
// Verify WindowServer geometry, not AX's requested rectangle. Never reuse
// a virtual display while any meaningful piece of the previous window is on it.
bool gd_window_safe_return_rect(const CGRect *frame, const CGRect *physical,
                                const CGRect *owned) {
    if (!frame || !physical || CGRectIsNull(*frame) || CGRectIsInfinite(*frame)
        || CGRectIsEmpty(*frame) || CGRectIsEmpty(*physical)) return false;
    CGRect visible=CGRectIntersection(*frame,*physical);
    if (CGRectIsNull(visible) || visible.size.width < MIN(160.,frame->size.width)
        || visible.size.height < MIN(80.,frame->size.height)) return false;
    // The title area must remain accessible on the real screen.
    CGRect title=CGRectMake(frame->origin.x,frame->origin.y,frame->size.width,MIN(32.,frame->size.height));
    CGRect visibleTitle=CGRectIntersection(title,*physical);
    if (CGRectIsNull(visibleTitle) || visibleTitle.size.width<MIN(80.,title.size.width)
        || visibleTitle.size.height<MIN(12.,title.size.height)) return false;
    if (owned && !CGRectIsEmpty(*owned)) {
        CGRect overlap=CGRectIntersection(*frame,*owned);
        if (!CGRectIsNull(overlap) && overlap.size.width>1. && overlap.size.height>1.) return false;
    }
    return true;
}

bool gd_window_returned_to_physical(CGWindowID wid,pid_t pid,uint64_t started,
                                     uint32_t originalDisplay,uint32_t ownedDisplay,bool minimized) {
    @autoreleasepool {
        int presence=uh_app_window_presence(wid,pid);
        uint64_t live=uh_app_process_start(pid);
        if (presence==0 || (live && live!=started)) return true;
        if (presence!=1 || !started || live!=started || uh_app_desktop_state()!=1) return false;
        CGDirectDisplayID target=originalDisplay;
        if (!CGDisplayIsActive(target) || target==ownedDisplay)target=CGMainDisplayID();
        if (!CGDisplayIsActive(target) || target==ownedDisplay) return false;
        NSArray *info=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow,wid));
        NSDictionary *row=info.firstObject;CGRect current;
        if (!row || [row[(__bridge NSString *)kCGWindowNumber] unsignedIntValue]!=wid
            || [row[(__bridge NSString *)kCGWindowOwnerPID] intValue]!=pid
            || [row[(__bridge NSString *)kCGWindowLayer] intValue]!=0 || !uh_input_rect(row,&current)
            || uh_app_process_start(pid)!=started) return false;
        CGRect real=CGDisplayBounds(target),owned=CGRectZero;
        if (ownedDisplay && CGDisplayIsActive(ownedDisplay))owned=CGDisplayBounds(ownedDisplay);
        if (minimized && ![row[(__bridge NSString *)kCGWindowIsOnscreen] boolValue]) {
            CGRect ax;
            id el=gd_window_element(wid,pid,&ax);
            if (el && [uh_input_ax((__bridge AXUIElementRef)el,kAXMinimizedAttribute) boolValue])
                return true;
        }
        return gd_window_safe_return_rect(&current,&real,&owned);
    }
}

void uh_layout_window(CGWindowID wid, pid_t pid, uint64_t started, UHAppLayout *layout,
                      bool activate, bool restore, uint32_t width, uint32_t height, CGDirectDisplayID destination, void *initialScreen, uint32_t density) {
    @autoreleasepool {
        CGRect frame;
        if (!started || uh_app_process_start(pid) != started || uh_app_desktop_state() != 1) return;
        if (activate) {
            id element = gd_window_element(wid,pid,&frame);
            if (!element && AXIsProcessTrusted()) {
                // An explicit app selection may arrive while AX is still
                // publishing the window list for the newly attached display.
                // Make the known owning process frontmost first, then resolve
                // the exact selected window. Never move another AX element.
                // LaunchServices/AppKit activation works even while the
                // AX provider has not republished its windows.
                NSRunningApplication *running=[NSRunningApplication runningApplicationWithProcessIdentifier:pid];
                if(running && uh_app_process_start(pid)==started)[running activateWithOptions:0];
                id owner=CFBridgingRelease(AXUIElementCreateApplication(pid));
                if (owner && uh_app_process_start(pid)==started) {
                    AXUIElementRef app=(__bridge AXUIElementRef)owner;
                    AXUIElementSetMessagingTimeout(app,0.15f);
                    AXUIElementSetAttributeValue(app,kAXFrontmostAttribute,kCFBooleanTrue);
                    for(int attempt=0;attempt<3 && !element;attempt++){
                        usleep(40000);
                        if(uh_app_process_start(pid)!=started || uh_app_desktop_state()!=1)return;
                        element=gd_window_element(wid,pid,&frame);
                    }
                }
            }
            if (!element) return;
            AXUIElementRef target = (__bridge AXUIElementRef)element;
            if ([uh_input_ax(target,kAXMinimizedAttribute) boolValue]) {
                AXUIElementSetAttributeValue(target,kAXMinimizedAttribute,kCFBooleanFalse);
                for (int i=0;i<32 && !uh_layout_rect(wid,pid,&frame);i++) usleep(15000);
            }
        }
        if (!uh_layout_rect(wid, pid, &frame)) return;
        // AXFrontmost and AXRaise below target the exact document. Launch
        // Services activation can block a background host for over a second.
        if (!AXIsProcessTrusted()) return;
        id application = CFBridgingRelease(AXUIElementCreateApplication(pid));
        if (!application) return;
        AXUIElementRef app = (__bridge AXUIElementRef)application;
        AXUIElementSetMessagingTimeout(app, 0.25f);
        id match = gd_window_element(wid,pid,&frame);
        if (!match || uh_app_process_start(pid) != started) return;
        AXUIElementRef window = (__bridge AXUIElementRef)match;
        if (activate) {
            AXUIElementSetAttributeValue(app, kAXFrontmostAttribute, kCFBooleanTrue);
            AXUIElementSetAttributeValue(window, kAXMainAttribute, kCFBooleanTrue);
            AXUIElementPerformAction(window, kAXRaiseAction);
        }
        if (layout->detached || (restore ? !layout->changed : (!width || !height))) return;
        if (layout->changed && !uh_input_same_rect(frame, layout->applied)) {
            layout->detached = true;
            return;
        }
        Boolean writable = false;
        if (![uh_input_ax(window, kAXSubroleAttribute) isEqual:(__bridge NSString *)kAXStandardWindowSubrole] ||
            [uh_input_ax(window, CFSTR("AXFullScreen")) boolValue] ||
            [uh_input_ax(window, kAXModalAttribute) boolValue]) return;
        bool resize = AXUIElementIsAttributeSettable(window, kAXSizeAttribute, &writable) == kAXErrorSuccess && writable;
        if (!resize && !destination && !restore) return;
        CGRect wanted = layout->original;
        if (!restore) {
            CGDirectDisplayID display = destination;
            uint32_t count = 0;
            if (destination) {
                if (!gd_extended(destination)) return;
            } else if (CGGetDisplaysWithRect(frame, 1, &display, &count) != kCGErrorSuccess || !count) return;
            CGRect area = CGDisplayBounds(display);
            wanted.size = CGSizeMake(MIN(width, area.size.width), MIN(height, area.size.height));
            wanted.origin.x = MAX(CGRectGetMinX(area), MIN(frame.origin.x, CGRectGetMaxX(area)-wanted.size.width));
            wanted.origin.y = MAX(CGRectGetMinY(area), MIN(frame.origin.y, CGRectGetMaxY(area)-wanted.size.height));
            if (destination) {
                wanted = uh_virtual_work_area(display);
            }
        }
        if (uh_input_same_rect(wanted, frame) || uh_app_desktop_state() != 1 ||
            uh_app_process_start(pid) != started) return;
        if (resize) {
            AXValueRef size = AXValueCreate(kAXValueCGSizeType, &wanted.size);
            if (!size) return;
            AXError result = AXUIElementSetAttributeValue(window, kAXSizeAttribute, size);
            CFRelease(size);
            // Some apps reject sizes constrained by their old monitor; moving
            // first and sizing again on the owned display is still meaningful.
            if (result != kAXErrorSuccess && !destination) return;
        }
        // Measure the application's minimum width while it still belongs
        // to its original display. Moving it first can cause WindowServer
        // to snap it back to the main display during the mode change.
        CGRect measured;
        if (initialScreen && destination && !layout->changed && !restore &&
            uh_ax_rect(window, &measured) && uh_app_process_start(pid) == started) {
            CGRect full = CGDisplayBounds(destination);
            // Apps enforce both minimum width and minimum height (e.g. Calendar).
            // Budget the menu bar/dock too. A partially overhanging 375×800
            // document is not a valid result on a landscape phone.
            double minWidth = ceil(measured.size.width + full.size.width - wanted.size.width);
            double minHeight = ceil(measured.size.height + full.size.height - wanted.size.height);
            double growth = MAX(minWidth / MAX(1.,full.size.width), minHeight / MAX(1.,full.size.height));
            // Match phone_size rounding on the other axis. Rounding both
            // axes up can cause a second mode change for the same viewport.
            double fitWidth = MAX(minWidth, round(full.size.width * growth));
            double fitHeight = MAX(minHeight, round(full.size.height * growth));
            if (growth > 1 && fitWidth <= 2304 && fitHeight <= 2304 &&
                gd_virtual_resize(initialScreen, destination, fitWidth, fitHeight, density)) {
                wanted = uh_virtual_work_area(destination);
            }
        }
        if (!CGPointEqualToPoint(frame.origin, wanted.origin)) {
            AXValueRef pos = AXValueCreate(kAXValueCGPointType, &wanted.origin);
            if (pos) {
                AXUIElementSetAttributeValue(window, kAXPositionAttribute, pos);
                CFRelease(pos);
                // AppKit clamps an initial resize to the available space on
                // the old display. Reapply after crossing to the new screen.
                if (resize && (destination || restore) && uh_app_process_start(pid) == started) {
                    AXValueRef finalSize = AXValueCreate(kAXValueCGSizeType, &wanted.size);
                    if (finalSize) {
                        AXUIElementSetAttributeValue(window, kAXSizeAttribute, finalSize);
                        CFRelease(finalSize);
                    }
                }
            }
        }
        // The target screen can apply AX move and size asynchronously. During
        // initial placement only, wait for the move, then retry an ignored
        // size request once on that display. Never resize a user-moved window
        // or interfere with a running session's dialogs.
        if (!restore && destination && resize && !layout->changed) {
            for (int i = 0; i < 8; i++) {
                usleep(15000);
                CGRect current;
                if (!uh_layout_rect(wid, pid, &current)) break;
                if (!CGRectIntersectsRect(CGDisplayBounds(destination), current)) continue;
                if (fabs(current.size.width-wanted.size.width)<2 &&
                    fabs(current.size.height-wanted.size.height)<2 &&
                    CGRectContainsRect(CGDisplayBounds(destination), current)) break;
                if (i < 3) continue;
                if (uh_app_process_start(pid) != started || uh_app_desktop_state() != 1) break;
                // A titled window may be clamped below a taller menu bar
                // than the provisional work area. Fit the actual origin,
                // avoiding a few pixels of overhang and a needless mode change.
                CGRect full = CGDisplayBounds(destination);
                CGSize fit = wanted.size;
                if (CGRectContainsPoint(full, current.origin) &&
                    fabs(current.origin.x-wanted.origin.x) <= 96 &&
                    fabs(current.origin.y-wanted.origin.y) <= 96) {
                    fit.width = MIN(fit.width, CGRectGetMaxX(full) - current.origin.x);
                    fit.height = MIN(fit.height, CGRectGetMaxY(full) - current.origin.y);
                }
                AXValueRef finalSize = AXValueCreate(kAXValueCGSizeType, &fit);
                if (finalSize) {
                    AXUIElementSetAttributeValue(window, kAXSizeAttribute, finalSize);
                    CFRelease(finalSize);
                }
                break;
            }
        }
        if (restore) return;
        if (!layout->changed) layout->original = frame;
        for (int i = 0; i < 12; i++) {
            usleep(8000);
            CGRect actual;
            if (uh_layout_rect(wid, pid, &actual) && !uh_input_same_rect(frame, actual)) {
                CGRect measured;
                if (uh_ax_rect(window,&measured)) actual=measured;
                bool stable = layout->changed && uh_input_same_rect(layout->applied, actual);
                layout->applied = actual;
                layout->changed = true;
                if (stable) break;
            }
        }
    }
}

// Retained accessibility element and a single supported action. Holding a
// button never invokes an action until its release revalidates the same target.
@interface UHWindowClick : NSObject
@property(nonatomic, strong) id element;
@property(nonatomic, copy) NSString *action;
@end
@implementation UHWindowClick
@end

// Chrome exposes a transparent AXGroup over the tab strip. A hit there
// has no press action, but its sibling AXTabGroup contains the real tabs.
// Resolve only a unique tab in that same window, on both press and release.
static id uh_tab_hit(id hit, id window, CGPoint point) {
    AXUIElementRef overlay = (__bridge AXUIElementRef)hit;
    if (![uh_input_ax(overlay, kAXRoleAttribute) isEqual:(__bridge NSString *)kAXGroupRole]) return nil;
    id parent = uh_input_ax(overlay, kAXParentAttribute);
    if (!uh_input_ax_type(parent)) return nil;
    NSArray *siblings = uh_input_ax((__bridge AXUIElementRef)parent, kAXChildrenAttribute);
    if (![siblings isKindOfClass:NSArray.class] || siblings.count > 16) return nil;
    id match = nil;
    for (id sibling in siblings) {
        if (!uh_input_ax_type(sibling) || [sibling isEqual:hit]) continue;
        AXUIElementRef group = (__bridge AXUIElementRef)sibling;
        if (![uh_input_ax(group, kAXRoleAttribute) isEqual:(__bridge NSString *)kAXTabGroupRole]) continue;
        CGRect bounds, cover;
        if (!uh_ax_rect(group, &bounds) || !uh_ax_rect(overlay, &cover) ||
            !uh_input_same_rect(bounds, cover) || !CGRectContainsPoint(bounds, point)) continue;
        NSArray *tabs = uh_input_ax(group, kAXChildrenAttribute);
        if (![tabs isKindOfClass:NSArray.class] || tabs.count > 256) return nil;
        for (id item in tabs) {
            if (!uh_input_ax_type(item)) continue;
            AXUIElementRef tab = (__bridge AXUIElementRef)item;
            CGRect frame;
            if (!uh_ax_rect(tab, &frame) || !CGRectContainsPoint(frame, point)) continue;
            if (match || ![uh_input_ax(tab, kAXSubroleAttribute) isEqual:@"AXTabButton"] ||
                ![uh_input_ax(tab, kAXWindowAttribute) isEqual:window]) return nil;
            match = item;
        }
    }
    if (!match) return nil;
    // Preserve the tab's own controls (for example its close button).
    NSArray *children = uh_input_ax((__bridge AXUIElementRef)match, kAXChildrenAttribute);
    if (![children isKindOfClass:NSArray.class]) return match;
    for (id child in children) {
        if (!uh_input_ax_type(child)) continue;
        AXUIElementRef button = (__bridge AXUIElementRef)child;
        CGRect frame;
        if (uh_ax_rect(button, &frame) && CGRectContainsPoint(frame, point) &&
            [uh_input_ax(button, kAXRoleAttribute) isEqual:(__bridge NSString *)kAXButtonRole] &&
            [uh_input_ax(button, kAXWindowAttribute) isEqual:window]) return child;
    }
    return match;
}

static UHWindowClick *uh_find_window_click(id hit, id window, uint8_t button) {
    for (int depth = 0; depth < 8 && uh_input_ax_type(hit) && ![hit isEqual:window]; depth++) {
        AXUIElementRef element = (__bridge AXUIElementRef)hit;
        id role = uh_input_ax(element, kAXRoleAttribute);
        if ([uh_input_ax(element, kAXSubroleAttribute) isEqual:(__bridge NSString *)kAXSecureTextFieldSubrole])
            return nil;
        CFArrayRef actions = NULL;
        if (AXUIElementCopyActionNames(element, &actions) != kAXErrorSuccess) actions = NULL;
        NSArray *available = actions ? CFBridgingRelease(actions) : nil;
        NSString *action = button == 1 ? (__bridge NSString *)kAXPressAction :
                                          (__bridge NSString *)kAXShowMenuAction;
        Boolean focusable = false;
        if (button == 1 &&
            ([role isEqual:(__bridge NSString *)kAXTextFieldRole] ||
             [role isEqual:(__bridge NSString *)kAXTextAreaRole]) &&
            AXUIElementIsAttributeSettable(element, kAXFocusedAttribute, &focusable) == kAXErrorSuccess &&
            focusable) action = @"gdesk-focus-text";
        else if (![available containsObject:action]) action = nil;
        if (action) {
            UHWindowClick *target = [UHWindowClick new];
            target.element = hit;
            target.action = action;
            return target;
        }
        id parent = uh_input_ax(element, kAXParentAttribute);
        if ([parent isEqual:hit]) break;
        hit = parent;
    }
    return nil;
}

void uh_app_input_click_release(const void *target) {
    if (target) CFRelease((CFTypeRef)target);
}

bool uh_app_input_click_activate(int32_t pid, uint64_t started, const void *pressed, const void *released) {
    @autoreleasepool {
        UHWindowClick *down = (__bridge UHWindowClick *)pressed;
        UHWindowClick *up = (__bridge UHWindowClick *)released;
        if (!down || !up || ![down.element isEqual:up.element] ||
            ![down.action isEqual:up.action] || !AXIsProcessTrusted() ||
            uh_app_process_start(pid) != started || !started) return false;
        AXUIElementRef element = (__bridge AXUIElementRef)up.element;
        if ([up.action isEqual:@"gdesk-focus-text"]) {
            return AXUIElementSetAttributeValue(element, kAXFocusedAttribute, kCFBooleanTrue) == kAXErrorSuccess;
        }
        return AXUIElementPerformAction(element, (__bridge CFStringRef)up.action) == kAXErrorSuccess;
    }
}

// Public Accessibility APIs do not expose a CG window ID. Match the actual
// focused window by unique geometry and reject ambiguity, sheets and modal UI.
static bool uh_input_focus_matches(pid_t pid, CGRect expected, const CGPoint *point,
                                   bool keyboard, uint8_t clickMode, const void **target) {
    AXUIElementRef system = AXUIElementCreateSystemWide();
    if (!system) return false;
    AXUIElementSetMessagingTimeout(system, 0.04f);
    CFTypeRef value = NULL;
    AXError status = AXUIElementCopyAttributeValue(system, kAXFocusedApplicationAttribute, &value);
    CFRelease(system);
    id app = value ? CFBridgingRelease(value) : nil;
    // Chromium may report no focused UI element when changing tabs. In
    // that state even the system-wide AXFocusedApplication has no value.
    // Require independent frontmost checks, then verify the original window
    // and the hit/focused element as usual. Never override another AX app.
    if (status == kAXErrorNoValue &&
        NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == pid) {
        if (!app) app = CFBridgingRelease(AXUIElementCreateApplication(pid));
        if (!uh_input_ax_type(app) || ![uh_input_ax((__bridge AXUIElementRef)app, kAXFrontmostAttribute) isEqual:@YES])
            return false;
    } else if (status != kAXErrorSuccess) return false;
    if (!uh_input_ax_type(app)) return false;
    AXUIElementRef appAX = (__bridge AXUIElementRef)app;
    pid_t frontPID = 0;
    if (AXUIElementGetPid(appAX, &frontPID) != kAXErrorSuccess || frontPID != pid) return false;
    AXUIElementSetMessagingTimeout(appAX, 0.04f);
    id focused = uh_input_ax(appAX, kAXFocusedWindowAttribute);
    if (!uh_input_ax_type(focused)) return false;
    AXUIElementRef win = (__bridge AXUIElementRef)focused;
    NSArray *keys = @[(__bridge NSString *)kAXRoleAttribute, (__bridge NSString *)kAXPositionAttribute,
        (__bridge NSString *)kAXSizeAttribute, (__bridge NSString *)kAXModalAttribute, @"AXSheets"];
    CFArrayRef values = NULL;
    if (AXUIElementCopyMultipleAttributeValues(win, (__bridge CFArrayRef)keys, 0, &values) != kAXErrorSuccess)
        return false;
    NSArray *attrs = CFBridgingRelease(values);
    if (attrs.count != keys.count || ![attrs[0] isEqual:(__bridge NSString *)kAXWindowRole]) return false;
    if ([attrs[3] isEqual:@YES] ||
        ([attrs[4] isKindOfClass:[NSArray class]] && [attrs[4] count] != 0)) return false;
    AXValueRef pos = (__bridge AXValueRef)attrs[1];
    AXValueRef size = (__bridge AXValueRef)attrs[2];
    CGRect actual = CGRectZero;
    if (CFGetTypeID(pos) != AXValueGetTypeID() || CFGetTypeID(size) != AXValueGetTypeID() ||
        !AXValueGetValue(pos, kAXValueCGPointType, &actual.origin) ||
        !AXValueGetValue(size, kAXValueCGSizeType, &actual.size) ||
        !uh_input_same_rect(actual, expected)) return false;
    if (point) {
        // WindowServer's rectangle list includes transparent/click-through
        // windows. Ask the system which accessibility element is actually at
        // the point, then require the same selected and focused AX window.
        AXUIElementRef systemHit = AXUIElementCreateSystemWide();
        if (!systemHit) return false;
        AXUIElementSetMessagingTimeout(systemHit, 0.04f);
        AXUIElementRef element = NULL;
        AXError error = AXUIElementCopyElementAtPosition(systemHit, point->x, point->y, &element);
        CFRelease(systemHit);
        id hit = element ? CFBridgingRelease(element) : nil;
        pid_t hitPID = 0;
        if (error != kAXErrorSuccess || !uh_input_ax_type(hit) ||
            AXUIElementGetPid((__bridge AXUIElementRef)hit, &hitPID) != kAXErrorSuccess ||
            hitPID != pid) return false;
        id originalHit = hit;
        bool sameWindow = [hit isEqual:focused];
        for (int depth = 0; !sameWindow && depth < 12 && uh_input_ax_type(hit); depth++) {
            AXUIElementRef el = (__bridge AXUIElementRef)hit;
            id container = uh_input_ax(el, kAXWindowAttribute);
            if (uh_input_ax_type(container)) {
                sameWindow = [container isEqual:focused];
                break;
            }
            id parent = uh_input_ax(el, kAXParentAttribute);
            if ([parent isEqual:hit]) break;
            hit = parent;
            sameWindow = [hit isEqual:focused];
        }
        if (!sameWindow) return false;
        if (target && clickMode) {
            id tab = uh_tab_hit(originalHit, focused, *point);
            UHWindowClick *click = uh_find_window_click(tab ?: originalHit, focused, clickMode);
            if (click) *target = (__bridge_retained const void *)click;
        }
    }
    if (keyboard) {
        id focus = uh_input_ax(appAX, kAXFocusedUIElementAttribute);
        if (!uh_input_ax_type(focus)) return false;
        AXUIElementRef el = (__bridge AXUIElementRef)focus;
        if ([uh_input_ax(el, kAXSubroleAttribute) isEqual:(__bridge NSString *)kAXSecureTextFieldSubrole])
            return false;
        if (![focus isEqual:focused] && ![uh_input_ax(el, kAXWindowAttribute) isEqual:focused])
            return false;
    }
    return true;
}

int32_t gd_virtual_key_target(CGDirectDisplayID display);
// Accessibility position/size and caret bounds only. Do not read field text.
bool gd_input_focus_rect(pid_t pid, uint64_t started, uint32_t window, uint32_t display, double out[8]) {
    @autoreleasepool {
#define FOCUS_FAIL(reason) do { if(getenv("GDESK_FOCUS_TRACE")) fprintf(stderr,"focus AX failure: %s\n",reason); return false; } while(0)

        if (!out || !AXIsProcessTrusted()) FOCUS_FAIL("permission");
        NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
        if (!front) FOCUS_FAIL("no foreground");
        pid_t expected = pid ? pid : front.processIdentifier;
        uint64_t identity = started ? started : uh_app_process_start(expected);
        if (!identity || uh_app_process_start(expected) != identity) FOCUS_FAIL("identity");
        if (!display && front.processIdentifier != expected) FOCUS_FAIL("front scope");
        if (display && pid && gd_virtual_key_target(display) != expected) FOCUS_FAIL("virtual key scope");
        id app = CFBridgingRelease(AXUIElementCreateApplication(expected));
        if (!app) FOCUS_FAIL("app");
        AXUIElementRef appAX = (__bridge AXUIElementRef)app;
        AXUIElementSetMessagingTimeout(appAX, 0.08f);
        id focus = uh_input_ax(appAX, kAXFocusedUIElementAttribute);
        if (!uh_input_ax_type(focus)) FOCUS_FAIL("no focused element");
        AXUIElementRef field = (__bridge AXUIElementRef)focus;
        if ([uh_input_ax(field,kAXSubroleAttribute) isEqual:(__bridge NSString *)kAXSecureTextFieldSubrole]) FOCUS_FAIL("secure");
        id role = uh_input_ax(field,kAXRoleAttribute);
        if (!([role isEqual:@"AXTextField"] || [role isEqual:@"AXTextArea"] ||
              [role isEqual:@"AXComboBox"] || [uh_input_ax(field,CFSTR("AXEditable")) boolValue])) FOCUS_FAIL("not editable");
        CGRect rect=CGRectNull;
        id selection=uh_input_ax(field,kAXSelectedTextRangeAttribute);
        if (selection && CFGetTypeID((__bridge CFTypeRef)selection)==AXValueGetTypeID()) {
            CFTypeRef value=NULL;
            if (AXUIElementCopyParameterizedAttributeValue(field,kAXBoundsForRangeParameterizedAttribute,(__bridge CFTypeRef)selection,&value)==kAXErrorSuccess && value) {
                if (CFGetTypeID(value)==AXValueGetTypeID()) AXValueGetValue((AXValueRef)value,kAXValueCGRectType,&rect);
                CFRelease(value);
                if (!CGRectIsNull(rect) && rect.size.width==0) rect.size.width=1;
            }
        }
        if (CGRectIsNull(rect) || CGRectIsEmpty(rect)) {
            if (!uh_ax_rect(field,&rect)) FOCUS_FAIL("no field bounds");
        }
        CGRect bounds=CGRectNull;
        if (display) bounds=CGDisplayBounds(display);
        else if (window) {
            NSArray *rows=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow,window));
            for (NSDictionary *row in rows) {
                if ([row[(__bridge NSString *)kCGWindowNumber] unsignedIntValue]==window &&
                    [row[(__bridge NSString *)kCGWindowOwnerPID] intValue]==expected &&
                    uh_input_rect(row,&bounds)) break;
            }
        }
        if (CGRectIsNull(bounds) || CGRectIsEmpty(bounds) || CGRectIsInfinite(rect)) FOCUS_FAIL("capture bounds");
        if (uh_app_process_start(expected)!=identity || ![uh_input_ax(appAX,kAXFocusedUIElementAttribute) isEqual:focus]) FOCUS_FAIL("focus changed");
        if ((!pid || !display) && NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier!=expected) FOCUS_FAIL("foreground changed");
        if (pid && display && gd_virtual_key_target(display)!=expected) FOCUS_FAIL("virtual focus changed");
        double values[8]={rect.origin.x,rect.origin.y,rect.size.width,rect.size.height,bounds.origin.x,bounds.origin.y,bounds.size.width,bounds.size.height};
        memcpy(out,values,sizeof(values));
        return true;
#undef FOCUS_FAIL
    }
}

bool gd_text_focused(pid_t pid, uint64_t started) {
    @autoreleasepool {
        if (!started || uh_app_process_start(pid) != started || !AXIsProcessTrusted()) return false;
        id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
        if (!app) return false;
        AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)app, 0.08f);
        id focus = uh_input_ax((__bridge AXUIElementRef)app, kAXFocusedUIElementAttribute);
        if (!uh_input_ax_type(focus)) return false;
        AXUIElementRef field = (__bridge AXUIElementRef)focus;
        id role = uh_input_ax(field, kAXRoleAttribute);
        return [role isEqual:@"AXTextField"] || [role isEqual:@"AXTextArea"] ||
            [role isEqual:@"AXComboBox"] || [uh_input_ax(field, CFSTR("AXEditable")) boolValue];
    }
}

bool uh_app_input_point(uint32_t id, int32_t pid, uint64_t started, uint32_t width, uint32_t height,
                        bool hasPoint, bool keyboard, uint16_t x, uint16_t y, double point[2],
                        uint8_t clickMode, const void **target) {
    @autoreleasepool {
        if (!started || !AXIsProcessTrusted() || !CGPreflightPostEventAccess() ||
            uh_app_process_start(pid) != started) return false;
        CFArrayRef list = CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly |
                         kCGWindowListExcludeDesktopElements, kCGNullWindowID);
        if (!list) return false;
        NSArray<NSDictionary *> *windows = CFBridgingRelease(list);
        NSString *number = (__bridge NSString *)kCGWindowNumber;
        NSString *owner = (__bridge NSString *)kCGWindowOwnerPID;
        NSString *layer = (__bridge NSString *)kCGWindowLayer;
        NSString *alpha = (__bridge NSString *)kCGWindowAlpha;
        CGRect r = CGRectZero;
        bool found = false;
        for (NSDictionary *w in windows) {
            if ([w[number] unsignedIntValue] != id) continue;
            found = [w[owner] intValue] == pid && [w[layer] intValue] == 0 &&
                    [w[alpha] doubleValue] > 0.01 &&
                    [w[(__bridge NSString *)kCGWindowSharingState] intValue] != kCGWindowSharingNone &&
                    uh_input_rect(w, &r) &&
                    fabs(r.size.width - width) <= 1 && fabs(r.size.height - height) <= 1;
            break;
        }
        if (!found) return false;
        CGPoint at = CGPointMake(r.origin.x + (r.size.width - 1) * (x / 65535.0),
                                 r.origin.y + (r.size.height - 1) * (y / 65535.0));
        for (NSDictionary *w in windows) {
            if ([w[number] unsignedIntValue] == id || [w[owner] intValue] != pid) continue;
            CGRect other;
            if (uh_input_rect(w, &other) && uh_input_same_rect(r, other)) return false;
        }
        if (!uh_input_focus_matches(pid, r, hasPoint ? &at : NULL, keyboard, clickMode, target)) return false;
        point[0] = at.x;
        point[1] = at.y;
        return uh_app_process_start(pid) == started;
    }
}

static bool post_input_text(int32_t pid, const uint16_t *text, size_t len, int64_t tag) {
    if (len == 0 || len > 256) return false;
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
    if (!source) return false;
    CGEventRef down = CGEventCreateKeyboardEvent(source, 0, true);
    CGEventRef up = CGEventCreateKeyboardEvent(source, 0, false);
    if (down && up) {
        CGEventKeyboardSetUnicodeString(down, len, text);
        CGEventKeyboardSetUnicodeString(up, 0, NULL);
        CGEventSetFlags(down, 0);
        CGEventSetFlags(up, 0);
        CGEventSetIntegerValueField(down, kCGEventSourceUserData, tag);
        CGEventSetIntegerValueField(up, kCGEventSourceUserData, tag);
        if (pid > 0) {
            CGEventPostToPid(pid, down);
            CGEventPostToPid(pid, up);
        } else {
            CGEventPost(kCGHIDEventTap, down);
            CGEventPost(kCGHIDEventTap, up);
        }
    }
    bool posted = down && up;
    if (down) CFRelease(down);
    if (up) CFRelease(up);
    CFRelease(source);
    return posted;
}

void uh_app_input_text(int32_t pid, uint64_t started, const uint16_t *text, size_t len, int64_t tag) {
    if (pid > 0 && started && uh_app_process_start(pid) == started)
        post_input_text(pid, text, len, tag);
}

// 1 = inserted, 0 = unsupported (use event fallback), -1 = uncertain.
static int gd_insert_focused_text(pid_t pid, const uint16_t *text, size_t len) {
    if (!AXIsProcessTrusted() || !len || len > 256) return false;
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (!app) return false;
    AXUIElementSetMessagingTimeout(app, 0.08f);
    id focused = uh_input_ax(app, kAXFocusedUIElementAttribute);
    CFRelease(app);
    if (!uh_input_ax_type(focused)) return 0;
    AXUIElementRef field = (__bridge AXUIElementRef)focused;
    AXUIElementSetMessagingTimeout(field, 0.08f);
    pid_t target=0;
    if (AXUIElementGetPid(field,&target)!=kAXErrorSuccess || target!=pid) return -1;
    id role=uh_input_ax(field,kAXRoleAttribute);
    id subrole=uh_input_ax(field,kAXSubroleAttribute);
    if ([subrole isEqual:(__bridge NSString*)kAXSecureTextFieldSubrole] ||
        !([role isEqual:(__bridge NSString*)kAXTextFieldRole] ||
          [role isEqual:(__bridge NSString*)kAXTextAreaRole] ||
          [role isEqual:(__bridge NSString*)kAXComboBoxRole])) return 0;
    Boolean settable=false;
    AXError can=AXUIElementIsAttributeSettable(field,kAXSelectedTextAttribute,&settable);
    if (can!=kAXErrorSuccess || !settable) return 0;
    // Check the foreground target again; never overwrite an entire AX value
    // or redirect typing into a background window. Setter replaces selection.
    if (NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier!=pid || uh_app_desktop_state()!=1) return -1;
    NSString *value=[[NSString alloc] initWithCharacters:text length:len];
    AXError result=AXUIElementSetAttributeValue(field,kAXSelectedTextAttribute,(__bridge CFTypeRef)value);
    if (result==kAXErrorSuccess) return 1;
    // If the setter might already have modified text, avoid a second delivery.
    return (result==kAXErrorAttributeUnsupported || result==kAXErrorNotImplemented ||
            result==kAXErrorIllegalArgument) ? 0 : -1;
}

bool gd_desktop_input_text(const uint16_t *text, size_t len, int64_t tag) {
    @autoreleasepool {
        if (!CGPreflightPostEventAccess() || uh_app_desktop_state() != 1) return false;
        NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
        pid_t pid = front.processIdentifier;
        if (pid > 0 && front.active && !front.terminated &&
            front.activationPolicy == NSApplicationActivationPolicyRegular &&
            NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == pid) {
            // Committed phone input is text, not a physical key. Prefer the
            // real editable selection to prevent a macOS input method or Dock
            // from consuming a Unicode event. Fall back for unsupported apps.
            int inserted=gd_insert_focused_text(pid,text,len);
            if(inserted!=0) return inserted>0;
            if(NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier!=pid || uh_app_desktop_state()!=1) return false;
            return post_input_text(pid, text, len, tag);
        }
        return post_input_text(0, text, len, tag);
    }
}

void uh_app_input_scroll(int32_t pid, uint64_t started, double x, double y,
                         int32_t dx, int32_t dy, int64_t tag) {
    if (!started || uh_app_process_start(pid) != started) return;
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
    if (!source) return;
    CGEventRef event = CGEventCreateScrollWheelEvent2(source, kCGScrollEventUnitPixel, 2, dy, dx, 0);
    CFRelease(source);
    if (!event) return;
    CGEventSetLocation(event, CGPointMake(x, y));
    CGEventSetFlags(event, 0);
    CGEventSetIntegerValueField(event, kCGEventSourceUserData, tag);
    CGEventPostToPid(pid, event);
    CFRelease(event);
}

bool gd_virtual_input_screen(CGDirectDisplayID display) {
    return gd_extended(display) && uh_app_desktop_state() == 1 &&
        AXIsProcessTrusted() && CGPreflightPostEventAccess();
}

// NSWorkspace's cached frontmost process can lag after an AX-initiated
// switch (especially for two documents in separate instances of one app).
// Ask Accessibility for the live frontmost process; keep the existing
// secure-field and dedicated-display geometry checks below.
static pid_t gd_front_pid(void) {
    id sys = CFBridgingRelease(AXUIElementCreateSystemWide());
    if (!sys) return 0;
    AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)sys, 0.04f);
    id app = uh_input_ax((__bridge AXUIElementRef)sys, kAXFocusedApplicationAttribute);
    pid_t pid = 0;
    if (uh_input_ax_type(app) && AXUIElementGetPid((__bridge AXUIElementRef)app, &pid) == kAXErrorSuccess)
        return pid;
    pid = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    if (pid <= 0) return 0;
    app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    if (!app) return 0;
    AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)app, 0.04f);
    return [uh_input_ax((__bridge AXUIElementRef)app, kAXFrontmostAttribute) isEqual:@YES] ? pid : 0;
}

bool gd_activate_scoped_window(CGWindowID wid, pid_t pid, uint64_t started) {
    @autoreleasepool {
        CGRect frame;
        if (!started || uh_app_process_start(pid)!=started || uh_app_desktop_state()!=1 || !AXIsProcessTrusted()) return false;
        NSRunningApplication *application=[NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        [application activateWithOptions:0];
        id app=CFBridgingRelease(AXUIElementCreateApplication(pid));
        if (!app) return false;
        AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)app,0.15f);
        AXUIElementSetAttributeValue((__bridge AXUIElementRef)app,kAXFrontmostAttribute,kCFBooleanTrue);
        id win=gd_window_element(wid,pid,&frame);
        for(int i=0; i<2 && !win; i++){
            usleep(45000);
            if(uh_app_process_start(pid)!=started || uh_app_desktop_state()!=1)return false;
            win=gd_window_element(wid,pid,&frame);
        }
        if(!win)return false;
        AXUIElementSetAttributeValue((__bridge AXUIElementRef)win,kAXMainAttribute,kCFBooleanTrue);
        AXUIElementPerformAction((__bridge AXUIElementRef)win,kAXRaiseAction);
        return true;
    }
}

static int32_t gd_virtual_focused_pid(CGDirectDisplayID display, bool keyboard) {
    @autoreleasepool {
        if (!gd_virtual_input_screen(display)) return 0;
        pid_t pid = gd_front_pid();
        if (pid <= 0) return 0;
        AXUIElementRef app = AXUIElementCreateApplication(pid);
        AXUIElementSetMessagingTimeout(app, 0.04f);
        id window = uh_input_ax(app, kAXFocusedWindowAttribute);
        id focus = uh_input_ax(app, kAXFocusedUIElementAttribute);
        CFRelease(app);
        if (!uh_input_ax_type(window) ||
            (keyboard && uh_input_ax_type(focus) && [uh_input_ax((__bridge AXUIElementRef)focus,
                kAXSubroleAttribute) isEqual:(__bridge NSString *)kAXSecureTextFieldSubrole])) return 0;
        CGRect area;
        id p = uh_input_ax((__bridge AXUIElementRef)window, kAXPositionAttribute);
        id z = uh_input_ax((__bridge AXUIElementRef)window, kAXSizeAttribute);
        if (!p || !z || CFGetTypeID((__bridge CFTypeRef)p) != AXValueGetTypeID() ||
            CFGetTypeID((__bridge CFTypeRef)z) != AXValueGetTypeID() ||
            !AXValueGetValue((__bridge AXValueRef)p, kAXValueCGPointType, &area.origin) ||
            !AXValueGetValue((__bridge AXValueRef)z, kAXValueCGSizeType, &area.size) ||
            CGRectIsEmpty(area) || !CGRectContainsRect(CGDisplayBounds(display), area) ||
            gd_front_pid() != pid) return 0;
        return pid;
    }
}

int32_t gd_virtual_key_target(CGDirectDisplayID display) {
    return gd_virtual_focused_pid(display, true);
}
int32_t gd_virtual_focus_owner(CGDirectDisplayID display) {
    return gd_virtual_focused_pid(display, false);
}

void gd_virtual_scroll(CGDirectDisplayID display, double x, double y,
                       int32_t dx, int32_t dy, int64_t tag) {
    if (!gd_virtual_input_screen(display) ||
        !CGRectContainsPoint(CGDisplayBounds(display), CGPointMake(x, y))) return;
    CGEventRef event = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 2, dy, dx);
    if (!event) return;
    CGEventSetLocation(event, CGPointMake(x, y));
    CGEventSetIntegerValueField(event, kCGEventSourceUserData, tag);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
}

bool gd_virtual_contains(CGDirectDisplayID display, CGWindowID wid, pid_t pid) {
    @autoreleasepool {
        CGRect frame;
        return gd_extended(display) && uh_layout_rect(wid, pid, &frame)
            && CGRectContainsRect(CGDisplayBounds(display), frame);
    }
}

static void uh_start_window_attempt(UHOutput *output, CGWindowID id, pid_t pid, size_t width, size_t height, int fps,
                      CGDirectDisplayID display, bool cursor, int attempts) {
    @autoreleasepool {
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
            completionHandler:^(SCShareableContent *content, NSError *error) {
            @synchronized(output) {
                if (output.stopped) return;
                SCWindow *target = nil;
                if (!error) {
                    for (SCWindow *w in content.windows) {
                        if (w.windowID == id && w.owningApplication.processID == pid && uh_app_window_eligible(w)) {
                            target = w;
                            break;
                        }
                    }
                }
                // A newly moved document can be missing or have stale geometry
                // in the SCK catalog. The owned screen is safe only when the
                // exact live CG window is wholly inside that same display.
                SCDisplay *screen = nil;
                if (display && !error) for (SCDisplay *d in content.displays)
                    if (d.displayID == display) { screen=d; break; }
                bool valid = display
                    ? !error && screen && gd_virtual_contains(display,id,pid)
                        && (!uh_privacy_active() || gd_privacy_app_virtual(display))
                        && CGRectEqualToRect(screen.frame,CGDisplayBounds(display))
                    : target && uh_window_still_valid(id,pid,target.frame.size);
                if (!valid) {
                    if (attempts>0 && uh_app_desktop_state()==1 && uh_app_window_presence(id,pid)!=0) {
                        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,120*NSEC_PER_MSEC),
                            dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
                                @synchronized(output){if(output.stopped)return;}
                                uh_start_window_attempt(output,id,pid,width,height,fps,display,cursor,attempts-1);
                            });
                    } else uh_capture_error(output.context,error);
                    return;
                }
                CGSize initial = target ? target.frame.size : CGSizeZero;
                SCContentFilter *filter = nil;
                SCStreamConfiguration *cfg = [SCStreamConfiguration new];
                CGRect screenFrame = CGRectZero;
                if (display) {
                    screenFrame = CGDisplayBounds(display);
                    // Capture the desktop composition of this dedicated screen, not the host's main screen.
                    filter = [[SCContentFilter alloc] initWithDisplay:screen excludingWindows:@[]];
                } else {
                    filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:target];
                }
                cfg.width = width;
                cfg.height = height;
                cfg.scalesToFit = YES;
                if (@available(macOS 14.0, *)) {
                    cfg.preservesAspectRatio = YES;
                    cfg.ignoreShadowsSingleWindow = YES;
                }
                cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
                cfg.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
                cfg.minimumFrameInterval = CMTimeMake(1, fps);
                cfg.queueDepth = 3;
                cfg.showsCursor = cursor; // Include the real pointer only for a negotiated native-cursor stream.
                cfg.capturesAudio = NO;
                SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:output];
                dispatch_queue_t queue = dispatch_queue_create("fun.gblg.gdesk.capture.window", DISPATCH_QUEUE_SERIAL);
                NSError *outputError = nil;
                if (![stream addStreamOutput:output type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:&outputError]) {
                    uh_capture_error(output.context, outputError);
                    return;
                }
                output.stream = stream;
                dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, queue);
                output.windowWatch = timer;
                __weak UHOutput *weakOutput = output;
                dispatch_source_set_timer(timer, dispatch_time(DISPATCH_TIME_NOW, 200 * NSEC_PER_MSEC),
                    200 * NSEC_PER_MSEC, 25 * NSEC_PER_MSEC);
                __block int misses=0;
                dispatch_source_set_event_handler(timer, ^{
                    @autoreleasepool {
                        UHOutput *out = weakOutput;
                        bool valid = display
                            ? gd_extended(display) && uh_app_desktop_state() == 1 &&
                                CGRectEqualToRect(screenFrame, CGDisplayBounds(display))
                                && gd_virtual_contains(display,id,pid)
                            : uh_window_still_valid(id, pid, initial);
                        if(valid)misses=0;else misses++;
                        // Don't keep streaming an empty owned display after the
                        // root disappears. Brief Space/DPI relayout is allowed.
                        if (out && !out.windowInvalid && misses>=3) [out invalidateWindow];
                    }
                });
                dispatch_resume(timer);
                [stream startCaptureWithCompletionHandler:^(NSError *err) {
                    if (err) @synchronized(output) {
                        if (!output.stopped) {output.windowInvalid = YES;uh_capture_error(output.context, err);}
                    }
                }];
            }
        }];
    }
}

void *uh_start_window(void *context, CGWindowID id, pid_t pid, size_t width, size_t height, int fps,
                      CGDirectDisplayID display, bool cursor) {
    @autoreleasepool {
        UHOutput *output=[UHOutput new];
        output.context=context;output.width=width;output.height=height;output.windowOnly=YES;
        uh_start_window_attempt(output,id,pid,width,height,fps,display,cursor,5);
        return (__bridge_retained void *)output;
    }
}


// When a borderless always-on-top notice window is visible, macOS treats the app
// as already having visible windows and skips auto-deminiaturizing the main window
// when the user clicks the Dock icon or switches back to GDesk.

static NSString *uh_catalog_icon(NSString *path) {
    NSImage *icon = [[NSWorkspace sharedWorkspace] iconForFile:path];
    NSRect bounds = NSMakeRect(0, 0, 20, 20);
    CGImageRef image = [icon CGImageForProposedRect:&bounds context:nil hints:nil];
    if (!image) return nil;
    CGColorSpaceRef rgb = CGColorSpaceCreateDeviceRGB();
    if (!rgb) return nil;
    CGContextRef ctx = CGBitmapContextCreate(NULL, 20, 20, 8, 80, rgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
    CGColorSpaceRelease(rgb);
    if (!ctx) return nil;
    CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
    CGContextDrawImage(ctx, CGRectMake(0, 0, 20, 20), image);
    CGImageRef small = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if (!small) return nil;
    NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithCGImage:small];
    CGImageRelease(small);
    NSData *png = [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    if (png.length == 0 || png.length > 2048) return nil;
    const uint8_t *bytes = png.bytes;
    const char hex[] = "0123456789abcdef";
    char buffer[4096];
    for (NSUInteger i = 0; i < png.length; ++i) {
        buffer[2 * i] = hex[bytes[i] >> 4];
        buffer[2 * i + 1] = hex[bytes[i] & 0xf];
    }
    return [[NSString alloc] initWithBytes:buffer length:png.length * 2 encoding:NSASCIIStringEncoding];
}

CFTypeRef uh_window_picker_art(const uint32_t *pairs, size_t count) {
    @autoreleasepool {
        NSMutableDictionary<NSNumber *, NSNumber *> *selected = [NSMutableDictionary new];
        for (size_t i = 0; i < MIN(count, 8); ++i) selected[@(pairs[2*i])] = @(pairs[2*i+1]);
        NSMutableArray<NSMutableDictionary *> *art = [NSMutableArray new];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
            completionHandler:^(SCShareableContent *content, NSError *error) {
            dispatch_group_t pending = dispatch_group_create();
            for (SCWindow *w in content.windows) {
                NSNumber *wid = @(w.windowID), *pid = @(w.owningApplication.processID);
                if (error || ![selected[wid] isEqual:pid]) continue;
                NSMutableDictionary *entry = [@{@"id": wid, @"pid": pid} mutableCopy];
                NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid.intValue];
                if (app.bundleURL.path.length) {
                    NSString *icon = uh_catalog_icon(app.bundleURL.path);
                    if (icon) entry[@"icon_png"] = icon;
                }
                @synchronized(art) { [art addObject:entry]; }
                if (!uh_app_window_eligible(w) || !uh_window_still_valid(w.windowID, pid.intValue, w.frame.size)) continue;
                if (@available(macOS 14.0, *)) {
                    SCStreamConfiguration *cfg = [SCStreamConfiguration new];
                    double scale = MIN(128.0 / w.frame.size.width, 80.0 / w.frame.size.height);
                    cfg.width = MAX(2, floor(w.frame.size.width * scale));
                    cfg.height = MAX(2, floor(w.frame.size.height * scale));
                    cfg.showsCursor = NO;
                    SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:w];
                    uint64_t start = uh_app_process_start(pid.intValue);
                    if (!start) continue;
                    dispatch_group_enter(pending);
                    [SCScreenshotManager captureImageWithFilter:filter configuration:cfg
                        completionHandler:^(CGImageRef image, NSError *captureError) {
                        if (image && !captureError && CGImageGetWidth(image) <= 128 && CGImageGetHeight(image) <= 80
                            && uh_app_process_start(pid.intValue) == start
                            && uh_window_still_valid(w.windowID, pid.intValue, w.frame.size)) {
                            NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithCGImage:image];
                            NSData *png = [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                            if (png.length > 0 && png.length <= 48 * 1024) {
                                NSMutableData *hex = [NSMutableData dataWithLength:png.length * 2];
                                const uint8_t *src = png.bytes;
                                char *dst = hex.mutableBytes;
                                const char *digits = "0123456789abcdef";
                                for (NSUInteger i = 0; i < png.length; ++i) {
                                    dst[2*i] = digits[src[i] >> 4];
                                    dst[2*i+1] = digits[src[i] & 15];
                                }
                                @synchronized(art) { entry[@"preview_png"] = [[NSString alloc] initWithData:hex encoding:NSASCIIStringEncoding]; }
                            }
                        }
                        dispatch_group_leave(pending);
                    }];
                }
            }
            dispatch_group_notify(pending, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
                dispatch_semaphore_signal(done);
            });
        }];
        dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
        @synchronized(art) {
            NSData *json = [NSJSONSerialization dataWithJSONObject:art options:0 error:NULL];
            return json ? CFBridgingRetain(json) : NULL;
        }
    }
}

static NSArray<NSURL *> *uh_catalog_roots(void) {
    return @[[NSURL fileURLWithPath:@"/System/Applications" isDirectory:YES],
             [NSURL fileURLWithPath:@"/Applications" isDirectory:YES],
             [NSURL fileURLWithPath:[NSHomeDirectory() stringByAppendingPathComponent:@"Applications"] isDirectory:YES]];
}

static BOOL uh_catalog_contains(NSURL *canonical) {
    for (NSURL *root in uh_catalog_roots()) {
        NSString *prefix = [root.URLByResolvingSymlinksInPath.path stringByAppendingString:@"/"];
        if ([canonical.path hasPrefix:prefix]) return YES;
    }
    return NO;
}

static NSBundle *uh_catalog_bundle(NSURL *url) {
    if (![url.pathExtension.lowercaseString isEqualToString:@"app"] || !uh_catalog_contains(url)) return nil;
    NSBundle *bundle = [NSBundle bundleWithURL:url];
    NSString *identity = bundle.bundleIdentifier;
    NSString *ownID = [NSBundle mainBundle].bundleIdentifier;
    NSString *exe = bundle.executableURL.URLByResolvingSymlinksInPath.path;
    id background = [bundle objectForInfoDictionaryKey:@"LSBackgroundOnly"];
    id agent = [bundle objectForInfoDictionaryKey:@"LSUIElement"];
    if (identity.length == 0 || identity.length > 255 || [identity isEqualToString:ownID] ||
        [identity.lowercaseString isEqualToString:@"fun.gblg.udphole"] ||
        ![[bundle objectForInfoDictionaryKey:@"CFBundlePackageType"] isEqual:@"APPL"] ||
        (background && (![background respondsToSelector:@selector(boolValue)] || [background boolValue])) ||
        (agent && (![agent respondsToSelector:@selector(boolValue)] || [agent boolValue])) ||
        ![exe hasPrefix:[url.path stringByAppendingString:@"/Contents/MacOS/"]] ||
        access(exe.fileSystemRepresentation, X_OK) != 0) return nil;
    return bundle;
}

CFTypeRef uh_app_catalog(bool withIcons) {
    @autoreleasepool {
        NSArray *keys = @[NSURLIsSymbolicLinkKey, NSURLLocalizedNameKey];
        NSMutableDictionary<NSString *, NSDictionary *> *byID = [NSMutableDictionary new];
        // Scan only conventional GUI application roots; never descend into packages.
        NSUInteger rootOrder = 0;
        for (NSURL *root in uh_catalog_roots()) {
            ++rootOrder;
            NSURL *base = root.URLByResolvingSymlinksInPath;
            NSDirectoryEnumerator<NSURL *> *entries = [[NSFileManager defaultManager] enumeratorAtURL:base
                includingPropertiesForKeys:keys options:NSDirectoryEnumerationSkipsPackageDescendants |
                NSDirectoryEnumerationSkipsHiddenFiles errorHandler:nil];
            NSUInteger visited = 0;
            for (NSURL *entry in entries) {
                @autoreleasepool {
                    if (++visited > 4096) break;
                    NSNumber *isLink;
                    if (![entry getResourceValue:&isLink forKey:NSURLIsSymbolicLinkKey error:NULL] ||
                        isLink.boolValue) {
                        [entries skipDescendants];
                        continue;
                    }
                    if (entries.level >= 3) [entries skipDescendants];
                    if (![entry.pathExtension.lowercaseString isEqualToString:@"app"]) continue;
                    [entries skipDescendants];
                    NSURL *url = entry.URLByResolvingSymlinksInPath;
                    NSBundle *bundle = uh_catalog_bundle(url);
                    if (!bundle) continue;
                    NSString *key = bundle.bundleIdentifier.lowercaseString;
                    NSDictionary *old = byID[key];
                    if (old && ([old[@"root"] unsignedIntegerValue] != rootOrder ||
                        [old[@"path"] compare:url.path options:NSLiteralSearch] != NSOrderedDescending)) continue;
                    NSString *name = [bundle objectForInfoDictionaryKey:@"CFBundleDisplayName"];
                    if (![name isKindOfClass:[NSString class]] || name.length == 0) {
                        if (![entry getResourceValue:&name forKey:NSURLLocalizedNameKey error:NULL]) name = nil;
                    }
                    if (name.length == 0) name = entry.lastPathComponent;
                    if ([name.pathExtension.lowercaseString isEqualToString:@"app"]) name = name.stringByDeletingPathExtension;
                    byID[key] = @{@"bundle": key, @"path": url.path, @"name": name, @"root": @(rootOrder)};
                }
            }
        }
        NSArray<NSDictionary *> *ordered = [byID.allValues sortedArrayUsingComparator:^NSComparisonResult(NSDictionary *a, NSDictionary *b) {
            NSComparisonResult order = [a[@"name"] localizedStandardCompare:b[@"name"]];
            return order == NSOrderedSame ? [a[@"bundle"] compare:b[@"bundle"]] : order;
        }];
        NSMutableArray *result = [NSMutableArray new];
        NSUInteger iconBudget = 2 * 1024 * 1024;
        for (NSDictionary *app in ordered) {
            if (result.count >= 1025) break;
            NSMutableDictionary *item = [app mutableCopy];
            [item removeObjectForKey:@"root"];
            if (withIcons && iconBudget > 0) {
                @autoreleasepool {
                    NSString *icon = uh_catalog_icon(app[@"path"]);
                    if (icon && icon.length <= iconBudget) {
                        item[@"icon_png"] = icon;
                        iconBudget -= icon.length;
                    }
                }
            }
            [result addObject:item];
        }
        NSData *json = [NSJSONSerialization dataWithJSONObject:result options:0 error:NULL];
        return json ? CFBridgingRetain(json) : NULL;
    }
}

static bool uh_app_matches(NSRunningApplication *running, NSURL *expected, NSString *bundle) {
    return running.processIdentifier > 0 && !running.terminated &&
           [running.bundleIdentifier.lowercaseString isEqualToString:bundle] &&
           [running.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:expected.path];
}

int32_t uh_app_running(const char *path, const char *identifier) {
    @autoreleasepool {
        NSString *appPath = [NSString stringWithUTF8String:path];
        NSString *bundleID = [NSString stringWithUTF8String:identifier];
        if (!appPath || !bundleID) return 0;
        NSURL *url = [NSURL fileURLWithPath:appPath isDirectory:YES].URLByResolvingSymlinksInPath;
        NSBundle *bundle = uh_catalog_bundle(url);
        if (![bundle.bundleIdentifier.lowercaseString isEqualToString:bundleID]) return 0;
        int32_t result = 0;
        for (NSRunningApplication *running in NSWorkspace.sharedWorkspace.runningApplications) {
            if (!uh_app_matches(running, url, bundleID)) continue;
            if (result) return -1;
            result = running.processIdentifier;
        }
        return result;
    }
}

int32_t uh_app_launch(const char *path, const char *identifier) {
    @autoreleasepool {
        NSString *appPath = [NSString stringWithUTF8String:path];
        NSString *bundleID = [NSString stringWithUTF8String:identifier];
        if (!appPath || !bundleID) return 0;
        NSURL *url = [NSURL fileURLWithPath:appPath isDirectory:YES].URLByResolvingSymlinksInPath;
        NSBundle *bundle = uh_catalog_bundle(url);
        if (![url.path isEqualToString:appPath] ||
            ![bundle.bundleIdentifier.lowercaseString isEqualToString:bundleID]) return 0;
        NSWorkspaceOpenConfiguration *cfg = [NSWorkspaceOpenConfiguration configuration];
        cfg.activates = YES;
        cfg.createsNewApplicationInstance = NO;
        cfg.promptsUserIfNeeded = NO;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        __block int32_t pid = 0;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (uh_app_desktop_state() != 1) {
                dispatch_semaphore_signal(done);
                return;
            }
            [[NSWorkspace sharedWorkspace] openApplicationAtURL:url configuration:cfg
                completionHandler:^(NSRunningApplication *running, NSError *error) {
                    if (!error && uh_app_matches(running, url, bundleID)) pid = running.processIdentifier;
                    dispatch_semaphore_signal(done);
                }];
        });
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) return 0;
        return pid;
    }
}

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
    if (!prompt) return AXIsProcessTrusted() && CGPreflightPostEventAccess();
    return AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)@{
        (__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES
    });
}

typedef struct {
    int32_t mode_id;
    uint32_t logical_w;
    uint32_t logical_h;
    uint32_t pixel_w;
    uint32_t pixel_h;
    uint32_t refresh_milli_hz;
    uint8_t usable_for_gui;
    uint8_t native_mode;
} GDDisplayModeInfo;

static CFDictionaryRef gd_all_display_mode_options(void) {
    return (__bridge CFDictionaryRef)@{
        (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES,
    };
}

size_t gd_list_modes(uint32_t display, GDDisplayModeInfo *out, size_t max_count, int32_t *current_id) {
    @autoreleasepool {
        CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
        if (!current) return 0;
        if (current_id) *current_id = CGDisplayModeGetIODisplayModeID(current);
        CGDisplayModeRelease(current);
        CFArrayRef modes = CGDisplayCopyAllDisplayModes(display, gd_all_display_mode_options());
        if (!modes) return 0;
        CFIndex count = CFArrayGetCount(modes);
        size_t written = 0;
        for (CFIndex i = 0; i < count && written < max_count; ++i) {
            CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
            double hz = CGDisplayModeGetRefreshRate(mode);
            uint32_t io_flags = CGDisplayModeGetIOFlags(mode);
            out[written].mode_id = CGDisplayModeGetIODisplayModeID(mode);
            out[written].logical_w = (uint32_t)CGDisplayModeGetWidth(mode);
            out[written].logical_h = (uint32_t)CGDisplayModeGetHeight(mode);
            out[written].pixel_w = (uint32_t)CGDisplayModeGetPixelWidth(mode);
            out[written].pixel_h = (uint32_t)CGDisplayModeGetPixelHeight(mode);
            out[written].refresh_milli_hz = hz > 0.0 ? (uint32_t)llround(hz * 1000.0) : 0;
            out[written].usable_for_gui = CGDisplayModeIsUsableForDesktopGUI(mode) ? 1 : 0;
            out[written].native_mode = (io_flags & 0x02000000u) != 0 ? 1 : 0;
            ++written;
        }
        CFRelease(modes);
        return written;
    }
}

// A CoreGraphics display ID may be reassigned after reconnect. Use the display's
// persistent UUID to associate a temporary resolution recovery record.
bool gd_display_uuid(uint32_t display, uint8_t *output) {
    CFUUIDRef uuid = CGDisplayCreateUUIDFromDisplayID(display);
    if (!uuid || !output) { if (uuid) CFRelease(uuid); return false; }
    CFUUIDBytes bytes = CFUUIDGetUUIDBytes(uuid);
    memcpy(output, &bytes, 16);
    CFRelease(uuid);
    return true;
}

// Keep copied mode objects alive until CoreGraphics finishes configuring the display.
bool gd_set_mode_id(uint32_t display, int32_t target_id, bool restore,
                    int32_t *original, int32_t *applied) {
    @autoreleasepool {
        CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
        if (!current) return false;
        int32_t before = CGDisplayModeGetIODisplayModeID(current);
        CGDisplayModeRelease(current);
        if (restore && before != *applied) return false;
        if (target_id == before) return false;
        CFArrayRef modes = CGDisplayCopyAllDisplayModes(display, gd_all_display_mode_options());
        if (!modes) return false;
        bool changed = false;
        for (CFIndex i = 0; i < CFArrayGetCount(modes); ++i) {
            CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
            if (CGDisplayModeGetIODisplayModeID(mode) != target_id) continue;
            CGDisplayConfigRef config;
            if (CGBeginDisplayConfiguration(&config) != kCGErrorSuccess) break;
            if (CGConfigureDisplayWithDisplayMode(config, display, mode, NULL) != kCGErrorSuccess) {
                CGCancelDisplayConfiguration(config);
                break;
            }
            changed = CGCompleteDisplayConfiguration(config, kCGConfigureForAppOnly) == kCGErrorSuccess;
            if (changed) {
                *original = before;
                *applied = target_id;
            }
            break;
        }
        CFRelease(modes);
        return changed;
    }
}

uint32_t gd_display_at_point(double x, double y) {
    CGDirectDisplayID display = 0;
    uint32_t count = 0;
    if (CGGetDisplaysWithPoint(CGPointMake(x, y), 1, &display, &count) == kCGErrorSuccess && count > 0) {
        return display;
    }
    return CGMainDisplayID();
}

bool gd_display_current_metrics(uint32_t display, int32_t *mode_id,
                                uint32_t *logical_w, uint32_t *logical_h,
                                uint32_t *pixel_w, uint32_t *pixel_h) {
    CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
    if (!current) return false;
    if (mode_id) *mode_id = CGDisplayModeGetIODisplayModeID(current);
    if (logical_w) *logical_w = (uint32_t)CGDisplayModeGetWidth(current);
    if (logical_h) *logical_h = (uint32_t)CGDisplayModeGetHeight(current);
    if (pixel_w) *pixel_w = (uint32_t)CGDisplayModeGetPixelWidth(current);
    if (pixel_h) *pixel_h = (uint32_t)CGDisplayModeGetPixelHeight(current);
    CGDisplayModeRelease(current);
    return true;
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

static bool uh_exclude_privacy_windows(NSSet<NSNumber *> *excludedIds, char *err_buf, size_t err_len) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block bool ok = true;
    __block NSString *errMsg = nil;
    NSArray<UHOutput *> *outputs = nil;
    @synchronized(uh_privacy_lock()) {
        outputs = [uh_active_outputs() copy];
    }

    // WindowServer may not have published the transparent windows yet.
    // Retry only enumeration, never issue overlapping stream updates.
    __block SCShareableContent *content = nil;
    NSArray<SCWindow *> *excluded = nil;
    dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC);
    for (int attempt = 0; attempt < 6; ++attempt) {
        if (attempt) usleep(60000);
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO
          completionHandler:^(SCShareableContent *snapshot, NSError *error) {
            content = error ? nil : snapshot;
            dispatch_semaphore_signal(sem);
        }];
        if (dispatch_semaphore_wait(sem, deadline) != 0) {
            uh_copy_err(err_buf, err_len, "获取 ScreenCaptureKit 窗口列表超时");
            return false;
        }
        excluded = uh_excluded_windows(content, excludedIds);
        if (excluded.count == excludedIds.count) break;
    }
    if (excluded.count != excludedIds.count) {
        uh_copy_err(err_buf, err_len, "ScreenCaptureKit 未找到全部隐私屏窗口，已取消");
        return false;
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
        if (!target) {
            @synchronized(outputs) {
                ok = false;
                errMsg = @"无法确认采集显示器，已取消隐私屏";
            }
            continue;
        }
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:excluded];
        dispatch_group_enter(group);
        [stream updateContentFilter:filter completionHandler:^(NSError *updateErr) {
            if (updateErr) {
                @synchronized(outputs) {
                    ok = false;
                    errMsg = @"更新 ScreenCaptureKit 排除过滤器失败";
                }
            }
            dispatch_group_leave(group);
        }];
    }
    if (dispatch_group_wait(group, deadline) != 0) {
        uh_copy_err(err_buf, err_len, "更新 ScreenCaptureKit 过滤器超时");
        return false;
    }
    if (!ok) {
        uh_copy_err(err_buf, err_len, errMsg ? errMsg.UTF8String : "更新采集过滤器失败");
        return false;
    }
    return true;
}

// Only this process's independently extended app outputs are exempt.
// A real monitor, another process's virtual screen, mirror or primary
// always remains subject to the original cover verification.
static NSArray<NSScreen *> *uh_privacy_screens_on_main(void) {
    uint32_t count = 0;
    CGDirectDisplayID active[64];
    if (CGGetActiveDisplayList(64, active, &count) != kCGErrorSuccess || count >= 64) return nil;
    NSMutableSet<NSNumber *> *required = [NSMutableSet new];
    for (uint32_t i = 0; i < count; ++i) {
        if (!gd_privacy_app_virtual(active[i])) [required addObject:@(active[i])];
    }
    NSMutableArray<NSScreen *> *screens = [NSMutableArray new];
    NSMutableSet<NSNumber *> *found = [NSMutableSet new];
    for (NSScreen *screen in [NSScreen screens]) {
        NSNumber *display = screen.deviceDescription[@"NSScreenNumber"];
        if (![display isKindOfClass:[NSNumber class]]) return nil;
        if (![required containsObject:display]) continue;
        if ([found containsObject:display]) return nil;
        [found addObject:display];
        [screens addObject:screen];
    }
    return [found isEqualToSet:required] ? screens : nil;
}

static NSSet<NSNumber *> *uh_privacy_display_ids_on_main(NSArray<NSScreen *> *screens) {
    NSMutableSet<NSNumber *> *ids = [NSMutableSet new];
    for (NSScreen *screen in screens) {
        NSNumber *display = screen.deviceDescription[@"NSScreenNumber"];
        if (![display isKindOfClass:[NSNumber class]]) return nil;
        [ids addObject:display];
    }
    return ids;
}

static bool uh_privacy_cover_verified_on_main(void) {
    if (uh_app_desktop_state() != 1 || !g_privacy_key_tap ||
        !CGEventTapIsEnabled(g_privacy_key_tap)) return false;
    NSArray<NSScreen *> *screens = uh_privacy_screens_on_main();
    NSSet<NSNumber *> *displayIds = uh_privacy_display_ids_on_main(screens);
    if (screens.count == 0 || screens.count != g_privacy_windows.count ||
        displayIds.count != screens.count ||
        ![displayIds isEqualToSet:g_privacy_display_ids]) return false;

    // AppKit visibility alone does not prove the WindowServer still lists the window.
    NSArray<NSDictionary *> *entries = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    if (!entries) return false;
    NSMutableDictionary<NSNumber *, NSDictionary *> *ownWindows = [NSMutableDictionary new];
    for (NSDictionary *entry in entries) {
        NSNumber *number = entry[(__bridge NSString *)kCGWindowNumber];
        NSNumber *owner = entry[(__bridge NSString *)kCGWindowOwnerPID];
        if (number && owner.intValue == getpid()) ownWindows[number] = entry;
    }
    NSMutableSet<NSNumber *> *covered = [NSMutableSet new];
    for (NSWindow *win in g_privacy_windows) {
        NSScreen *screen = win.screen;
        NSNumber *display = screen.deviceDescription[@"NSScreenNumber"];
        if (!win.isVisible || !win.isOpaque || win.alphaValue != 1.0 ||
            win.level != NSScreenSaverWindowLevel ||
            !(win.occlusionState & NSWindowOcclusionStateVisible) ||
            !display || ![displayIds containsObject:display] || [covered containsObject:display] ||
            !NSEqualRects(win.frame, screen.frame)) return false;
        NSDictionary *entry = ownWindows[@(win.windowNumber)];
        NSDictionary *bounds = entry[(__bridge NSString *)kCGWindowBounds];
        CGRect rect;
        if (!bounds || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &rect) ||
            !CGRectEqualToRect(rect, CGDisplayBounds(display.unsignedIntValue))) return false;
        [covered addObject:display];
    }
    return [covered isEqualToSet:displayIds];
}

static void uh_privacy_stop_watch_on_main(void) {
    ++g_privacy_watch_generation;
    if (g_privacy_watch) {
        dispatch_source_cancel(g_privacy_watch);
        g_privacy_watch = nil;
    }
    g_privacy_display_ids = nil;
}

static void uh_privacy_start_watch_on_main(void) {
    uint64_t generation = g_privacy_watch_generation;
    g_privacy_watch = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
    if (!g_privacy_watch) {
        @synchronized(uh_privacy_lock()) {
            if (g_privacy_loss_cb) g_privacy_loss_cb(g_privacy_disconnect_ctx);
        }
        return;
    }
    dispatch_source_set_timer(g_privacy_watch, dispatch_time(DISPATCH_TIME_NOW, 250 * NSEC_PER_MSEC),
                              250 * NSEC_PER_MSEC, 30 * NSEC_PER_MSEC);
    dispatch_source_set_event_handler(g_privacy_watch, ^{
        if (generation != g_privacy_watch_generation || uh_privacy_cover_verified_on_main()) return;
        // Report once, leaving the cover and local escape observer in place.
        @synchronized(uh_privacy_lock()) {
            if (g_privacy_loss_cb) g_privacy_loss_cb(g_privacy_disconnect_ctx);
        }
        uh_privacy_stop_watch_on_main();
    });
    dispatch_resume(g_privacy_watch);
}

static uint64_t g_privacy_generation = 0;

static void uh_close_privacy_windows_on_main(void) {
    uint64_t gen;
    @synchronized(uh_privacy_lock()) {
        gen = ++g_privacy_generation;
    }
    void (^cleanup)(void) = ^{
        @synchronized(uh_privacy_lock()) {
            if (gen != g_privacy_generation) return;
        }
        uh_privacy_stop_watch_on_main();
        uh_privacy_remove_stop_observer();
        if (g_privacy_windows) {
            for (NSWindow *win in g_privacy_windows) {
                [win orderOut:nil];
                [win close];
            }
            [g_privacy_windows removeAllObjects];
        }
        @synchronized(uh_privacy_lock()) {
            if (gen == g_privacy_generation) {
                [uh_privacy_window_ids() removeAllObjects];
            }
        }
    };
    if ([NSThread isMainThread]) {
        cleanup();
    } else {
        dispatch_async(dispatch_get_main_queue(), cleanup);
    }
}

bool uh_privacy_enable(void (*on_disconnect)(void *), void (*on_loss)(void *),
                       void *ctx, int64_t remote_tag,
                       char *err_buf, size_t err_len) {
    @autoreleasepool {
        __block NSMutableArray<NSWindow *> *created = [NSMutableArray new];
        __block NSMutableSet<NSNumber *> *ids = [NSMutableSet new];
        __block BOOL screens_ok = NO;
        __block BOOL stop_ok = NO;

        void (^createBlock)(void) = ^{
            uh_privacy_stop_watch_on_main();
            if (g_privacy_windows) {
                for (NSWindow *win in g_privacy_windows) {
                    [win orderOut:nil];
                    [win close];
                }
                [g_privacy_windows removeAllObjects];
            } else {
                g_privacy_windows = [NSMutableArray new];
            }

            NSArray<NSScreen *> *screens = uh_privacy_screens_on_main();
            g_privacy_display_ids = uh_privacy_display_ids_on_main(screens);
            if (screens.count == 0 || g_privacy_display_ids.count != screens.count) {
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
            g_privacy_generation++;
            g_privacy_disconnect_cb = on_disconnect;
            g_privacy_loss_cb = on_loss;
            g_privacy_disconnect_ctx = ctx;
            g_privacy_remote_tag = remote_tag;
            [uh_privacy_window_ids() setSet:ids];
        }

        if (!uh_exclude_privacy_windows(ids, err_buf, err_len)) {
            @synchronized(uh_privacy_lock()) {
                [uh_privacy_window_ids() removeAllObjects];
                g_privacy_disconnect_cb = NULL;
                g_privacy_loss_cb = NULL;
                g_privacy_disconnect_ctx = NULL;
            }
            uh_close_privacy_windows_on_main();
            return false;
        }

        void (^revealBlock)(void) = ^{
            for (NSWindow *win in created) {
                win.alphaValue = 1.0;
            }
            uh_privacy_start_watch_on_main();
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
            g_privacy_disconnect_cb = NULL;
            g_privacy_loss_cb = NULL;
            g_privacy_disconnect_ctx = NULL;
        }
        // Close windows asynchronously on main queue to avoid deadlock when main thread
        // is shutting down the Tokio runtime; g_privacy_generation prevents stale closes.
        uh_close_privacy_windows_on_main();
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
