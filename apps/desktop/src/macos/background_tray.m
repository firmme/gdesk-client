#import <AppKit/AppKit.h>
#import <stdbool.h>

typedef void (*GDeskMenuStatus)(const void *, unsigned char *, size_t);
typedef void (*GDeskMenuQuit)(const void *);

// The menu holds no NSApp delegate or event tap, and does not change activation policy.
// All native actions refer to the original root window even with several remote windows.
@interface GDeskBackgroundMenu : NSObject <NSMenuDelegate>
@property(nonatomic, weak) NSWindow *root;
@property(nonatomic, strong) NSStatusItem *item;
@property(nonatomic, strong) NSMenuItem *statusLine;
@property(nonatomic, strong) id activated;
@property(nonatomic, assign) const void *context;
@property(nonatomic, assign) GDeskMenuStatus readStatus;
@property(nonatomic, assign) GDeskMenuQuit requestQuit;
@property(nonatomic) BOOL closingToMenu;
@property(nonatomic) BOOL quitting;
@end

@implementation GDeskBackgroundMenu
- (void)showMain:(id)sender {
    (void)sender;
    NSWindow *window = self.root;
    if (!window) return;
    self.closingToMenu = NO;
    if (NSApp.hidden) [NSApp unhide:nil];
    [NSApp activateIgnoringOtherApps:YES];
    if (window.miniaturized) [window deminiaturize:nil];
    [window makeKeyAndOrderFront:nil];
}

- (void)quitApp:(id)sender {
    if (self.quitting || !self.requestQuit) return;
    self.quitting = YES;
    // A hidden window may get no redraw. Wake the root so eframe processes a
    // real root close through the same session/GUI/runtime teardown as before.
    [self showMain:sender];
    self.requestQuit(self.context);
}

- (void)menuNeedsUpdate:(NSMenu *)menu {
    (void)menu;
    unsigned char status[160] = {0};
    if (self.readStatus) self.readStatus(self.context, status, sizeof(status));
    self.statusLine.title = [NSString stringWithUTF8String:(const char *)status] ?: @"GDesk";
}

- (BOOL)ensureItem {
    if (!self.root || self.quitting) return NO;
    if (self.item) return self.item.visible && self.item.button != nil;
    NSStatusItem *item = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
    if (!item.button) {
        if (item) [NSStatusBar.systemStatusBar removeStatusItem:item];
        return NO;
    }
    NSImage *image = nil;
    if (@available(macOS 11.0, *)) {
        image = [NSImage imageWithSystemSymbolName:@"display.2" accessibilityDescription:@"GDesk"];
    }
    if (image) {
        item.button.image = image;
    } else {
        item.button.title = @"GDesk";
    }
    item.button.toolTip = @"GDesk";
    [item.button setAccessibilityLabel:@"GDesk"];
    NSMenu *menu = [[NSMenu alloc] initWithTitle:@"GDesk"];
    menu.autoenablesItems = NO;
    self.statusLine = [menu addItemWithTitle:@"GDesk 正在运行" action:nil keyEquivalent:@""];
    self.statusLine.enabled = NO;
    [menu addItem:NSMenuItem.separatorItem];
    [menu addItemWithTitle:@"打开 GDesk" action:@selector(showMain:) keyEquivalent:@""].target = self;
    [menu addItemWithTitle:@"退出 GDesk" action:@selector(quitApp:) keyEquivalent:@""].target = self;
    menu.delegate = self;
    item.menu = menu;
    self.item = item;
    return item.visible;
}

- (BOOL)hasOtherWindows {
    for (NSWindow *window in NSApp.windows) {
        if (window != self.root && window.isVisible && !window.miniaturized && window.canBecomeKeyWindow)
            return YES;
    }
    return NO;
}

- (void)removeItem {
    self.closingToMenu = NO;
    if (self.item) {
        self.item.menu.delegate = nil;
        self.item.menu = nil;
        [NSStatusBar.systemStatusBar removeStatusItem:self.item];
        self.item = nil;
        self.statusLine = nil;
    }
}
@end

// Accessed exclusively on the AppKit main thread.
static __weak GDeskBackgroundMenu *appMenu;
void gdesk_menu_wake_for_consent(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        GDeskBackgroundMenu *m = appMenu;
        if (m.closingToMenu || m.root.miniaturized) [m showMain:nil];
    });
}

void *gdesk_menu_new(void *nsView, const void *context, GDeskMenuStatus status, GDeskMenuQuit quit) {
    if (![NSThread isMainThread] || !nsView) return NULL;
    NSWindow *root = ((__bridge NSView *)nsView).window;
    if (!root) return NULL;
    GDeskBackgroundMenu *menu = [GDeskBackgroundMenu new];
    appMenu = menu;
    menu.root = root;
    menu.context = context;
    menu.readStatus = status;
    menu.requestQuit = quit;
    __weak GDeskBackgroundMenu *weakMenu = menu;
    menu.activated = [NSNotificationCenter.defaultCenter
        addObserverForName:NSApplicationDidBecomeActiveNotification object:NSApp
        queue:nil usingBlock:^(__unused NSNotification *note) {
            GDeskBackgroundMenu *m = weakMenu;
            if (m.closingToMenu && ![m hasOtherWindows]) [m showMain:nil];
        }];
    return (__bridge_retained void *)menu;
}

bool gdesk_menu_enable(void *handle, bool enable) {
    GDeskBackgroundMenu *m = (__bridge GDeskBackgroundMenu *)handle;
    if (enable) return [m ensureItem];
    [m removeItem];
    return false;
}

bool gdesk_menu_prepare_hide(void *handle) {
    GDeskBackgroundMenu *m = (__bridge GDeskBackgroundMenu *)handle;
    if (![m ensureItem]) return false;
    m.closingToMenu = YES;
    // Only hide the application when its main window is the last visible one.
    // Dock activation can then re-open it; active child sessions stay on screen.
    if (![m hasOtherWindows] && NSApp.active) [NSApp hide:nil];
    return true;
}

void gdesk_menu_drop(void *handle) {
    GDeskBackgroundMenu *m = (__bridge_transfer GDeskBackgroundMenu *)handle;
    [NSNotificationCenter.defaultCenter removeObserver:m.activated];
    [m removeItem];
    m.context = NULL;
    m.readStatus = NULL;
    m.requestQuit = NULL;
}
