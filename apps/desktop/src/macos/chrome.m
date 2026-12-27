// One AppKit material below the main winit content view. The renderer,
// responder chain, titlebar, drag regions and all remote viewports are untouched.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <stdatomic.h>

// Refer to the public 26.0 API through a local protocol so builds with an
// older SDK and existing macOS 14+ deployments keep working.
@protocol GDeskGlassSurface
- (void)setCornerRadius:(CGFloat)radius;
@end

enum { Material = 1, Dark = 2, IncreasedContrast = 4, Installed = 8 };
static _Atomic(unsigned) appearanceFlags;
static __weak NSView *mainRenderView;

@interface GDeskChromeBackdrop : NSView
@property(nonatomic,strong) NSView *material;
@end

@implementation GDeskChromeBackdrop
- (NSView *)hitTest:(NSPoint)point { return nil; } // Visual only, including child materials.
- (BOOL)isAccessibilityElement { return NO; }

- (instancetype)initWithFrame:(NSRect)frame {
    return [self initWithFrame:frame glassClass:NSClassFromString(@"NSGlassEffectView")];
}
- (instancetype)initWithFrame:(NSRect)frame glassClass:(Class)glass {
    if (!(self = [super initWithFrame:frame])) return nil;
    if (@available(macOS 26.0, *)) {
        if (glass) {
            self.material = [[glass alloc] initWithFrame:self.bounds];
            [(id<GDeskGlassSurface>)self.material setCornerRadius:0.0];
        }
    }
    if (!self.material) {
        NSVisualEffectView *frost = [[NSVisualEffectView alloc] initWithFrame:self.bounds];
        frost.material = NSVisualEffectMaterialSidebar;
        frost.blendingMode = NSVisualEffectBlendingModeBehindWindow;
        frost.state = NSVisualEffectStateFollowsWindowActiveState;
        self.material = frost;
    }
    self.material.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    [self addSubview:self.material];
    [[[NSWorkspace sharedWorkspace] notificationCenter] addObserver:self
        selector:@selector(accessibilityChanged:) name:NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification object:nil];
    return self;
}
- (void)dealloc { [[[NSWorkspace sharedWorkspace] notificationCenter] removeObserver:self]; }
- (void)accessibilityChanged:(NSNotification *)note {
    // Workspace changes do not have to arrive on the AppKit thread.
    if (NSThread.isMainThread) [self refreshAppearance];
    else dispatch_async(dispatch_get_main_queue(), ^{ [self refreshAppearance]; });
}
- (void)viewDidChangeEffectiveAppearance { [super viewDidChangeEffectiveAppearance]; [self refreshAppearance]; }
- (void)viewDidMoveToWindow { [super viewDidMoveToWindow]; if (self.window) [self refreshAppearance]; }
- (void)refreshAppearance {
    if (!self.material || !self.window) return;
    NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
    BOOL contrast = workspace.accessibilityDisplayShouldIncreaseContrast;
    BOOL reduce = workspace.accessibilityDisplayShouldReduceTransparency;
    BOOL dark = [[self.effectiveAppearance bestMatchFromAppearancesWithNames:@[NSAppearanceNameAqua,NSAppearanceNameDarkAqua]] isEqualToString:NSAppearanceNameDarkAqua];
    [self applyDark:dark reduce:reduce contrast:contrast];
}
- (void)applyDark:(BOOL)dark reduce:(BOOL)reduce contrast:(BOOL)contrast {
    self.material.hidden = reduce || contrast;
    atomic_store(&appearanceFlags, Installed | (self.material.hidden ? 0 : Material) | (dark ? Dark : 0) | (contrast ? IncreasedContrast : 0));
}
@end

void gd_install_main_material(void *rawView) {
    NSView *view = (__bridge NSView *)rawView;
    if (!NSThread.isMainThread || !view.window || view != view.window.contentView) return;
    mainRenderView = view;
    // Keep a system-colored floor even when the full-size titlebar is inactive.
    view.window.backgroundColor = NSColor.windowBackgroundColor;
    view.window.titlebarAppearsTransparent = YES;
    view.window.titlebarSeparatorStyle = NSTitlebarSeparatorStyleNone;
    // Never modify the frame view: even adding a sibling there can displace
    // the traffic lights or title on newer macOS. wgpu renders to a sublayer
    // of winit's backing layer. Put the visual-only view underneath that.
    // If the renderer owns the backing layer itself, use the opaque fallback.
    if (!view.layer || [view.layer isKindOfClass:NSClassFromString(@"CAMetalLayer")]) return;
    GDeskChromeBackdrop *back = [[GDeskChromeBackdrop alloc] initWithFrame:view.bounds];
    back.wantsLayer = YES;
    back.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    [view addSubview:back positioned:NSWindowBelow relativeTo:nil];
    back.layer.zPosition = -1.0;
    [back refreshAppearance];
}

unsigned gd_main_material_flags(void) { return atomic_load(&appearanceFlags); }

// Native controls can change sides under RTL and disappear in full screen.
// Geometry is read once per manager frame, never per video frame.
void gd_main_titlebar_clearance(float *left, float *right) {
    *left = 72; *right = 0;
    if (!NSThread.isMainThread) return;
    NSView *view = mainRenderView;
    NSWindow *window = view.window;
    if (!window) return;
    *left = 0;
    if (window.styleMask & NSWindowStyleMaskFullScreen) return;
    for (NSUInteger i=0; i<3; i++) {
        NSWindowButton button = (NSWindowButton[]){NSWindowCloseButton, NSWindowMiniaturizeButton, NSWindowZoomButton}[i];
        NSButton *control = [window standardWindowButton:button];
        if (!control || control.hidden || !control.superview) continue;
        NSRect box = [view convertRect:control.bounds fromView:control];
        if (NSMidX(box) < NSMidX(view.bounds)) *left = fmaxf(*left, NSMaxX(box)+4);
        else *right = fmaxf(*right, NSMaxX(view.bounds)-NSMinX(box)+4);
    }
}

// Weakly bind the *focused, exact title and content size* viewer on demand.
// No global AppKit orientation/aspect policy or root-window modification.
static NSMapTable<NSNumber *, NSWindow *> *gd_viewer_aspects;
bool gd_set_viewer_aspect(uintptr_t token, const char *title, double width, double height, double aspect) {
    if (![NSThread isMainThread] || !isfinite(aspect) || aspect <= 0.) return false;
    if (!gd_viewer_aspects) gd_viewer_aspects = [NSMapTable strongToWeakObjectsMapTable];
    NSNumber *key = @(token);
    NSWindow *window = [gd_viewer_aspects objectForKey:key];
    if (!window && title) {
        window = NSApp.keyWindow;
        if (!window || ![window.title isEqualToString:[NSString stringWithUTF8String:title]]) return false;
        NSSize size = window.contentView.bounds.size;
        if (fabs(size.width-width)>4. || fabs(size.height-height)>4.) return false;
        [gd_viewer_aspects setObject:window forKey:key];
    }
    if (!window) return false;
    [window setContentAspectRatio:NSMakeSize(aspect,1.)];
    return true;
}
void gd_clear_viewer_aspect(uintptr_t token) {
    if (![NSThread isMainThread]) {
        dispatch_async(dispatch_get_main_queue(), ^{ gd_clear_viewer_aspect(token); });
        return;
    }
    NSNumber *key = @(token);
    NSWindow *window = [gd_viewer_aspects objectForKey:key];
    if (window) [window setContentAspectRatio:NSZeroSize];
    [gd_viewer_aspects removeObjectForKey:key];
}
