//! Interactive smoke test against a disposable AppKit application, not user windows.
use super::*;
use protocol::app_window::Viewport;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opens a test app and temporarily attaches a display on an unlocked, authorized Mac"]
async fn virtual_app_round_trip() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let bundle = temp.path().join("Fixture.app/Contents");
    std::fs::create_dir_all(bundle.join("MacOS"))?;
    std::fs::write(
        bundle.join("Info.plist"),
        r#"<plist version="1.0"><dict>
        <key>CFBundleExecutable</key><string>fixture</string>
        <key>CFBundleIdentifier</key><string>fun.gblg.gdesk.virtualtest</string>
        <key>CFBundlePackageType</key><string>APPL</string></dict></plist>"#,
    )?;
    let exe = bundle.join("MacOS/fixture");
    let source = temp.path().join("fixture.m");
    std::fs::write(
        &source,
        r#"
#import <AppKit/AppKit.h>
@interface FixtureActions : NSObject
@property NSWindow *document;
@property NSPanel *popup;
- (void)choose:(id)sender;
@end
@implementation FixtureActions
- (void)choose:(id)sender {
    self.document.title = @"Popup selected";
    [self.popup orderOut:nil];
}
@end
int main(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        NSApp.appearance = [NSAppearance appearanceNamed:NSAppearanceNameAqua];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(120, 100, 1024, 420)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskResizable
            backing:NSBackingStoreBuffered defer:NO];
        // Like Books, the window is wider than the phone in either orientation.
        w.minSize = NSMakeSize(1001, 300);
        w.title = @"GDesk virtual screen test";
        w.backgroundColor = NSColor.whiteColor;
        NSTextField *field = [[NSTextField alloc] initWithFrame:NSInsetRect(w.contentView.bounds, 30, 30)];
        field.backgroundColor = NSColor.whiteColor;
        field.drawsBackground = YES;
        field.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
        [w.contentView addSubview:field];
        [w makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
        [w makeFirstResponder:nil];
        FixtureActions *actions = [FixtureActions new];
        actions.document = w;
        [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskRightMouseDown handler:^NSEvent *(NSEvent *e) {
            if (e.window != w || ![w.screen.localizedName isEqual:@"GDesk"]) return e;
            NSRect screen = w.screen.frame;
            NSPanel *panel = [[NSPanel alloc] initWithContentRect:
                NSMakeRect(screen.origin.x + 2, NSMaxY(screen) - 148, 34, 40)
                styleMask:NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
            panel.backgroundColor = NSColor.blackColor;
            panel.level = NSFloatingWindowLevel;
            NSButton *button = [NSButton buttonWithTitle:@"✓" target:actions action:@selector(choose:)];
            button.frame = NSMakeRect(0, 0, 34, 30);
            [panel.contentView addSubview:button];
            actions.popup = panel;
            [panel orderFrontRegardless];
            return nil;
        }];
        [NSTimer scheduledTimerWithTimeInterval:0.1 repeats:YES block:^(NSTimer *timer) {
            if ([w.title isEqual:@"GDesk virtual screen test"] && [field.stringValue isEqual:@"输入成功"]) w.title = @"Success";
        }];
        [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskScrollWheel handler:^NSEvent *(NSEvent *e) {
            if (e.window == w && NSPointInRect(e.locationInWindow, field.frame)) w.title = @"Scrolled";
            return e;
        }];
        [NSApp run];
    }
}"#,
    )?;
    assert!(
        Command::new("clang")
            .args([
                "-framework",
                "AppKit",
                "-fobjc-arc",
                "-Wno-deprecated-declarations"
            ])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .await?
            .success()
    );
    let child = Command::new(exe).kill_on_drop(true).spawn()?;
    let pid = child.id().unwrap();
    let find = || async {
        for _ in 0..40 {
            if let Some(window) = app_windows().await?.into_iter().find(|w| w.pid == pid) {
                return Ok::<_, anyhow::Error>(window);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("fixture unavailable")
    };
    let root = find().await?;
    let size = Some(Viewport::logical(390, 800));
    let mut layout = AppLayout::new(&root, size);
    let window = layout.prepare(true, size).await?;
    let display = layout.display();
    assert_ne!(display, 0);

    let [width, height] = layout.screen_size();
    assert_eq!(height, (width * 800 + 195) / 390);
    assert!(window.width >= 1001 && window.width <= width && window.height <= height);
    assert!(unsafe { gd_virtual_contains(display, window.id as _, pid as _) });
    let (frames, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let (failed, mut error) = watch::channel(None);
    let output = Box::new(Output {
        probe: None,
        size: (width as usize, height as usize),
        color: ColorMode::True,
        frames,
        failed,
        verified: Default::default(),
        audio: None,
        scratch: Mutex::new(Vec::new()),
    });
    let stream = Stream(unsafe {
        uh_start_window(
            Box::into_raw(output).cast(),
            window.id as _,
            pid as _,
            width as _,
            height as _,
            30,
            display,
        )
    });
    tokio::select! {
        _ = error.changed() => anyhow::bail!("capture failed"),
        res = timeout(Duration::from_secs(5), rx.changed()) => res.expect("no capture frame")?,
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        rx.borrow().1[400 * width as usize + width as usize / 2] > 180,
        "document missing from the full virtual screen"
    );
    let mut input = WindowInput::new(&window);
    input.set_display(display);
    assert!(input.foreground());
    assert!(
        !input.text_focused(),
        "fixture already had text focus before tap"
    );
    let point = Position {
        seq: 1,
        relative: false,
        x: 32000,
        // Click the document row verified in the captured frame above.
        y: (400 * 65535 / (height - 1)) as u16,
    };
    input.apply(Action::Button(0, true, point));
    input.apply(Action::Button(0, false, point));
    timeout(Duration::from_secs(2), async {
        while !input.text_focused() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.expect("click did not focus text field");
    input.apply(Action::AppText("输入成功".into()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(find().await?.title.ends_with("Success"));
    input.apply(Action::Scroll(0, 60, point));
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(find().await?.title.ends_with("Scrolled"));
    let popup_pixel = 111 * width as usize + 4;
    let background = rx.borrow().1[popup_pixel];
    input.apply(Action::Button(1, true, point));
    input.apply(Action::Button(1, false, point));
    timeout(Duration::from_secs(3), async {
        loop {
            if rx
                .borrow()
                .1
                .get(popup_pixel)
                .is_some_and(|luma| luma.abs_diff(background) > 35)
            {
                break;
            }
            rx.changed().await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await.expect("popup was not captured")?;
    // This panel sits to the left of the document, outside its old crop.
    let choice = Position {
        seq: 2,
        relative: false,
        x: (17 * 65535 / (width - 1)) as u16,
        y: (133 * 65535 / (height - 1)) as u16,
    };
    input.apply(Action::Button(0, true, choice));
    input.apply(Action::Button(0, false, choice));
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(find().await?.title.ends_with("Popup selected"));
    drop(input);
    drop(stream);
    layout.prepare(false, Some(Viewport::logical(390, 822))).await?;
    assert_eq!(layout.screen_size(), [width, (width * 822 + 195) / 390]);
    let landscape = layout
        .prepare(false, Some(Viewport::logical(740, 350)))
        .await?;
    let [width, height] = layout.screen_size();
    assert!(width > height && landscape.width <= width && landscape.height <= height);
    assert!(unsafe { gd_virtual_contains(display, landscape.id as _, pid as _) });
    drop(layout);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let restored = find().await?;
    assert_eq!((restored.width, restored.height), (root.width, root.height));
    Ok(())
}
