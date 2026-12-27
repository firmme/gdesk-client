// Read the current system cursor without sampling screen pixels. AppKit's
// legacy documented API can become unavailable; Rust retains the raw SCK path.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <stdatomic.h>
#import <stdint.h>

// Stable mapping to Rust CursorShape; -2 = not yet sampled, -1 = unavailable.
static atomic_int latest = ATOMIC_VAR_INIT(-2);
static atomic_bool pending = ATOMIC_VAR_INIT(false);
static NSDictionary<NSNumber *, NSNumber *> *known;

static uint64_t image_key(NSCursor *cursor) {
    if (!cursor) return 0;
    CGImageRef image = [cursor.image CGImageForProposedRect:NULL context:nil hints:nil];
    if (!image || CGImageGetWidth(image) > 256 || CGImageGetHeight(image) > 256) return 0;
    CGDataProviderRef provider = CGImageGetDataProvider(image);
    if (!provider) return 0;
    CFDataRef bytes = CGDataProviderCopyData(provider);
    if (!bytes) return 0;
    CFIndex size = CFDataGetLength(bytes);
    uint64_t hash = 1469598103934665603ULL;
    if (size > 0 && size <= 1024 * 1024) {
        const UInt8 *raw = CFDataGetBytePtr(bytes);
        for (CFIndex i = 0; i < size; i++) hash = (hash ^ raw[i]) * 1099511628211ULL;
        hash = (hash ^ CGImageGetWidth(image)) * 1099511628211ULL;
        hash = (hash ^ CGImageGetHeight(image)) * 1099511628211ULL;
    } else hash = 0;
    CFRelease(bytes);
    return hash;
}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static void add(NSMutableDictionary *map, NSCursor *cursor, int shape) {
    uint64_t hash = image_key(cursor);
    if (hash) map[@(hash)] = @(shape);
}
static void initialize_shapes(void) {
    if (known) return;
    NSMutableDictionary *map = [NSMutableDictionary dictionary];
    add(map, NSCursor.arrowCursor, 0);
    add(map, NSCursor.pointingHandCursor, 2);
    add(map, NSCursor.IBeamCursor, 3);
    add(map, NSCursor.IBeamCursorForVerticalLayout, 3);
    add(map, NSCursor.crosshairCursor, 5);
    add(map, NSCursor.operationNotAllowedCursor, 8);
    add(map, NSCursor.openHandCursor, 9);
    add(map, NSCursor.closedHandCursor, 9);
    add(map, NSCursor.resizeUpCursor, 10);
    add(map, NSCursor.resizeDownCursor, 10);
    add(map, NSCursor.resizeUpDownCursor, 10);
    add(map, NSCursor.resizeLeftCursor, 11);
    add(map, NSCursor.resizeRightCursor, 11);
    add(map, NSCursor.resizeLeftRightCursor, 11);
    if (@available(macOS 15.0, *)) {
        add(map, NSCursor.columnResizeCursor, 11);
        add(map, NSCursor.rowResizeCursor, 10);
        for (NSUInteger d = 1; d <= 3; ++d) {
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionTopLeft inDirections:(NSCursorFrameResizeDirections)d],12);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionBottomRight inDirections:(NSCursorFrameResizeDirections)d],12);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionTopRight inDirections:(NSCursorFrameResizeDirections)d],13);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionBottomLeft inDirections:(NSCursorFrameResizeDirections)d],13);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionTop inDirections:(NSCursorFrameResizeDirections)d],10);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionBottom inDirections:(NSCursorFrameResizeDirections)d],10);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionLeft inDirections:(NSCursorFrameResizeDirections)d],11);
            add(map,[NSCursor frameResizeCursorFromPosition:NSCursorFrameResizePositionRight inDirections:(NSCursorFrameResizeDirections)d],11);
        }
    }
    known = [map copy];
}
// Called only on the AppKit main thread; scope and availability are checked
// by the caller. Unknown/custom images approximate to the normal arrow.
int32_t gd_cursor_read_now(void) {
    @autoreleasepool {
        NSCursor *cursor = NSCursor.currentSystemCursor;
        if (!cursor) return -1;
        initialize_shapes();
        uint64_t key = image_key(cursor);
        if (!key) return 0;
        NSNumber *shape = known[@(key)];
        return shape ? shape.intValue : 0;
    }
}
#pragma clang diagnostic pop

// Never block an input or capture thread on AppKit. Only one queued probe
// can exist at a time; a stalled/hidden UI cannot accumulate work.
int32_t gd_cursor_latest(void) { return atomic_load_explicit(&latest, memory_order_acquire); }

int32_t gd_cursor_poll(void) {
    if (!atomic_exchange_explicit(&pending, true, memory_order_acq_rel)) {
        dispatch_async(dispatch_get_main_queue(), ^{
            int32_t shape = gd_cursor_read_now();
            atomic_store_explicit(&latest, shape, memory_order_release);
            atomic_store_explicit(&pending, false, memory_order_release);
        });
    }
    return atomic_load_explicit(&latest, memory_order_acquire);
}
