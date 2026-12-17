#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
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
@property(nonatomic) size_t width, height;
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic) BOOL stopped;
@end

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
        output.width = width;
        output.height = height;
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:YES
          completionHandler:^(SCShareableContent *content, NSError *error) {
            @synchronized(output) {
                if (output.stopped) return;
                SCDisplay *target = nil;
                for (SCDisplay *d in content.displays) {
                    if (d.displayID == display) target = d;
                }
                if (error || !target) { uh_failure(context); return; }
                SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:@[]];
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
