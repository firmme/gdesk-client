// Isolated AppKit smoke test. No system setting, account or TCC permission is changed.
// clang -fobjc-arc -framework Cocoa -framework QuartzCore tests/macos_chrome_smoke.m -o /tmp/chrome-test && /tmp/chrome-test
#import "../src/macos/chrome.m"
#include <assert.h>

int main(void) { @autoreleasepool {
    [NSApplication sharedApplication];
    NSWindow *win = [[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,600,400)
        styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable|NSWindowStyleMaskMiniaturizable|NSWindowStyleMaskResizable|NSWindowStyleMaskFullSizeContentView
        backing:NSBackingStoreBuffered defer:NO];
    win.titleVisibility = NSWindowTitleHidden; win.titlebarAppearsTransparent=YES;
    NSView *render = win.contentView; render.wantsLayer = YES;
    NSView *close = [win standardWindowButton:NSWindowCloseButton];
    NSRect boundsBefore=close.frame;
    gd_install_main_material((__bridge void *)render);
    assert(render == win.contentView && NSEqualRects(boundsBefore,close.frame));
    GDeskChromeBackdrop *back = (id)render.subviews.firstObject;
    assert([back isKindOfClass:GDeskChromeBackdrop.class]);
    if (@available(macOS 26.0,*)) assert([back.material isKindOfClass:NSClassFromString(@"NSGlassEffectView")]);
    assert([render hitTest:NSMakePoint(60,60)] == render && [back hitTest:NSMakePoint(60,60)] == nil);
    float leading=0, trailing=0;
    gd_main_titlebar_clearance(&leading,&trailing);
    assert(leading+trailing > 42 && leading+trailing < 145);
    NSView *buttonHit = [close hitTest:[close convertPoint:NSMakePoint(NSMidX(close.bounds),NSMidY(close.bounds)) toView:close.superview]];
    assert(buttonHit==close || [buttonHit isDescendantOf:close]);
    [win setContentSize:NSMakeSize(760,550)]; [render layoutSubtreeIfNeeded];
    assert(NSEqualRects(back.frame,render.bounds));
    for (NSAppearanceName name in @[NSAppearanceNameDarkAqua,NSAppearanceNameAqua]) {
        win.appearance=[NSAppearance appearanceNamed:name]; [back refreshAppearance];
        assert(!!(gd_main_material_flags() & Dark) == [name isEqualToString:NSAppearanceNameDarkAqua]);
    }
    [back applyDark:YES reduce:YES contrast:NO];
    assert(back.material.hidden && (gd_main_material_flags() & Material)==0);
    [back applyDark:NO reduce:NO contrast:YES];
    assert(back.material.hidden && (gd_main_material_flags() & IncreasedContrast)!=0);
    [back applyDark:NO reduce:NO contrast:NO];
    assert(!back.material.hidden && (gd_main_material_flags() & Material)!=0);
    GDeskChromeBackdrop *legacy=[[GDeskChromeBackdrop alloc] initWithFrame:render.bounds glassClass:nil];
    assert([legacy.material isKindOfClass:NSVisualEffectView.class]);
    puts("PASS: native/legacy material, resize, native titlebar geometry, input pass-through, appearance, accessibility restoration");
} return 0; }
