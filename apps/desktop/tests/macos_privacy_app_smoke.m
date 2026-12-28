// Real-window privacy coexistence acceptance. Run on an unlocked Mac with
// Screen Recording, Accessibility and Input Monitoring already authorized.
// Uses a disposable Chrome profile, never modifies a user's existing window.
// Compile: clang -fobjc-arc -fblocks tests/macos_privacy_app_smoke.m -framework Cocoa
// -framework ApplicationServices -framework ScreenCaptureKit -framework IOKit
// -framework CoreMedia -framework CoreVideo -framework CoreAudio -o /tmp/privacy-app-smoke
#import "../src/macos/capture.m"
#include <stdatomic.h>
static atomic_int lost;
static atomic_int frame_count;
static atomic_int green_frames;
static atomic_int failures;
void gd_screen_check_did_wake(void) {}
void uh_frame(void *p,const uint8_t *y,size_t ys,const uint8_t *uv,size_t uvs) {
    (void)y;(void)ys;(void)p;
    atomic_fetch_add(&frame_count,1);
    // 640x480: the central chroma sample of the disposable green page.
    if (uv && uv[120*uvs+320]<100 && uv[120*uvs+321]<100)
        atomic_fetch_add(&green_frames,1);
}
void uh_audio(void *p,const float *a,const float *b,size_t n) {}
void uh_failure(void *p) { atomic_fetch_add(&failures,1); }
void uh_permission_failure(void *p) { atomic_fetch_add(&failures,1); }
void uh_release(void *p) {}
static void stopped(void *p) {}
static void loss(void *p) { atomic_fetch_add(&lost,1); }

static bool verify_cover(void) {
    return uh_privacy_active() && uh_privacy_layout_verified() && !atomic_load(&lost);
}
static NSSet<NSNumber *> *active_displays(void) {
    CGDirectDisplayID displays[64]; uint32_t n=0;
    if (CGGetActiveDisplayList(64,displays,&n)!=kCGErrorSuccess || n>=64) return nil;
    NSMutableSet *ids=[NSMutableSet new];
    for(uint32_t i=0;i<n;i++) [ids addObject:@(displays[i])];
    return ids;
}
static CGWindowID find_chrome(pid_t pid) {
    for (int k=0;k<80;k++) {
        NSArray *entries=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionAll,kCGNullWindowID));
        for (NSDictionary *entry in entries) {
            if ([entry[(__bridge NSString *)kCGWindowOwnerPID] intValue]==pid
                && [entry[(__bridge NSString *)kCGWindowName] containsString:@"GDesk Privacy QA"])
                return [entry[(__bridge NSString *)kCGWindowNumber] unsignedIntValue];
        }
        usleep(100000);
    }
    return 0;
}
static int run_smoke(void) {
    if (uh_app_desktop_state()!=1 || !AXIsProcessTrusted() ||
        !CGPreflightScreenCaptureAccess() || !CGPreflightPostEventAccess() ||
        !CGPreflightListenEventAccess()) {
        fprintf(stderr,"SKIP: desktop/AX/screen/input permissions: %d/%d/%d/%d/%d\n",
            uh_app_desktop_state(),AXIsProcessTrusted(),CGPreflightScreenCaptureAccess(),
            CGPreflightPostEventAccess(),CGPreflightListenEventAccess());
        return 77;
    }
    NSString *root=[NSTemporaryDirectory() stringByAppendingPathComponent:NSUUID.UUID.UUIDString];
    [[NSFileManager defaultManager] createDirectoryAtPath:root withIntermediateDirectories:YES attributes:nil error:nil];
    NSString *page=[root stringByAppendingPathComponent:@"test.html"];
    [@"<!doctype html><title>GDesk Privacy QA</title><style>html,body{margin:0;height:100%;background:#00ff00}</style>"
        writeToFile:page atomically:YES encoding:NSUTF8StringEncoding error:nil];
    NSTask *chrome=[NSTask new];
    chrome.launchPath=@"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
    chrome.arguments=@[[@"--user-data-dir=" stringByAppendingString:[root stringByAppendingPathComponent:@"profile"]],
        @"--no-first-run",@"--no-default-browser-check",@"--disable-background-networking",@"--new-window",
        [NSURL fileURLWithPath:page].absoluteString];
    chrome.standardOutput=[NSFileHandle fileHandleWithNullDevice];
    chrome.standardError=[NSFileHandle fileHandleWithNullDevice];
    @try { [chrome launch]; } @catch(NSException *e) { return 2; }
    pid_t pid=chrome.processIdentifier;
    CGWindowID wid=find_chrome(pid);
    uint64_t start=uh_app_process_start(pid);
    CGRect original=CGRectZero, restored=CGRectZero;
    uint32_t mainDisplay=0, restoredDisplay=0, appDisplay=0;
    bool min=false, restoredMin=false;
    void *handle=NULL, *capture=NULL;
    UHAppLayout layout={0};
    char err[256]={0};
    int reason=0, result=1;
    bool snapshot=wid && gd_window_snapshot(wid,pid,start,&original,&mainDisplay,&min);
    NSSet *baseline=active_displays();
    if (!snapshot || !baseline || gd_privacy_app_virtual(CGMainDisplayID())) {
        fprintf(stderr,"FAIL: real Chrome window or main display unavailable\n"); goto cleanup;
    }
    if (!uh_privacy_enable(stopped,loss,NULL,0,err,sizeof(err))) {
        fprintf(stderr,"FAIL: privacy enable: %s\n",err); goto cleanup;
    }
    usleep(400000);
    if (!verify_cover()) { fprintf(stderr,"FAIL: initial cover\n"); goto cleanup; }
    for (int cycle=0;cycle<3;cycle++) {
        handle=gd_virtual_create(960,720,220,&appDisplay,&reason);
        if (!handle || !gd_privacy_app_virtual(appDisplay) || !verify_cover()) {
            fprintf(stderr,"FAIL: create cycle=%d reason=%d lost=%d\n",cycle,reason,atomic_load(&lost)); goto cleanup;
        }
        layout=(UHAppLayout){0};
        uh_layout_window(wid,pid,start,&layout,true,false,960,720,appDisplay,handle,220);
        for (int i=0;i<40 && !gd_virtual_contains(appDisplay,wid,pid);i++) usleep(25000);
        if (!gd_virtual_contains(appDisplay,wid,pid) || !verify_cover()) {
            fprintf(stderr,"FAIL: real window placement cycle=%d\n",cycle); goto cleanup;
        }
        atomic_store(&green_frames,0);atomic_store(&frame_count,0);atomic_store(&failures,0);
        capture=uh_start_window(NULL,wid,pid,640,480,30,appDisplay,false);
        for(int i=0;i<60 && !atomic_load(&green_frames) && !atomic_load(&failures);i++) usleep(50000);
        if (!atomic_load(&green_frames) || atomic_load(&failures) || !verify_cover()) {
            fprintf(stderr,"FAIL: real Chrome frame=%d green=%d failures=%d\n",atomic_load(&frame_count),atomic_load(&green_frames),atomic_load(&failures)); goto cleanup;
        }
        uh_stop(capture);capture=NULL;
        if (!gd_layout_virtual_resize(handle,appDisplay,wid,pid,start,&layout,720,960,220) || !verify_cover()) {
            fprintf(stderr,"FAIL: resize under privacy\n"); goto cleanup;
        }
        if (!gd_window_restore(wid,pid,start,&original,mainDisplay,min)) {
            fprintf(stderr,"FAIL: restore\n"); goto cleanup;
        }
        gd_virtual_release(handle);handle=NULL;
        for(int i=0;i<40 && ![active_displays() isEqualToSet:baseline];i++) usleep(50000);
        if (![active_displays() isEqualToSet:baseline] || !verify_cover() || !gd_window_snapshot(wid,pid,start,&restored,&restoredDisplay,&restoredMin)
            || restoredDisplay!=mainDisplay || !uh_input_same_rect(original,restored) || min!=restoredMin) {
            fprintf(stderr,"FAIL: original screen cover/window after release\n"); goto cleanup;
        }
        printf("PASS: Chrome cycle %d/3, captured document, resize, restored window, continuous cover\n",cycle+1);
        fflush(stdout);
    }
    result=0;
cleanup:
    if (capture) uh_stop(capture);
    if (snapshot && handle) gd_window_restore(wid,pid,start,&original,mainDisplay,min);
    if (handle) gd_virtual_release(handle);
    uh_privacy_disable();
    if (chrome.running) [chrome terminate];
    [chrome waitUntilExit];
    [[NSFileManager defaultManager] removeItemAtPath:root error:nil];
    return result;
}

int main(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            int rc=run_smoke();
            dispatch_async(dispatch_get_main_queue(), ^{ exit(rc); });
        });
        [NSApp run];
    }
    return 1;
}
