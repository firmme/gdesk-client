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
int main(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(120, 100, 640, 420)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskResizable
            backing:NSBackingStoreBuffered defer:NO];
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
        [NSTimer scheduledTimerWithTimeInterval:0.1 repeats:YES block:^(NSTimer *timer) {
            if (![w.title isEqual:@"Scrolled"] && [field.stringValue isEqual:@"输入成功"]) w.title = @"Success";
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
    let size = Some(Viewport {
        width: 390,
        height: 800,
    });
    let mut layout = AppLayout::new(&root, size);
    let window = layout.prepare(true, size).await?;
    let display = layout.display();
    assert_ne!(display, 0);
    assert_eq!((window.width, window.height), (390, 800));
    let (frames, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let (failed, mut error) = watch::channel(false);
    let output = Box::new(Output {
        probe: None,
        size: (390, 800),
        color: ColorMode::True,
        frames,
        failed,
        audio: None,
    });
    let stream = Stream(unsafe {
        uh_start_window(
            Box::into_raw(output).cast(),
            window.id as _,
            pid as _,
            390,
            800,
            30,
            display,
        )
    });
    tokio::select! {
        _ = error.changed() => anyhow::bail!("capture failed"),
        res = timeout(Duration::from_secs(5), rx.changed()) => res??,
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        rx.borrow().1[400 * 390 + 15] > 180,
        "white left inset missing"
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
        y: 32000,
    };
    input.apply(Action::Button(0, true, point));
    input.apply(Action::Button(0, false, point));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(input.text_focused());
    input.apply(Action::AppText("输入成功".into()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(find().await?.title, "Success");
    input.apply(Action::Scroll(0, 60, point));
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(find().await?.title, "Scrolled");
    drop(input);
    drop(stream);
    let landscape = layout
        .prepare(
            false,
            Some(Viewport {
                width: 740,
                height: 350,
            }),
        )
        .await?;
    assert_eq!((landscape.width, landscape.height), (740, 350));
    drop(layout);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let restored = find().await?;
    assert_eq!((restored.width, restored.height), (root.width, root.height));
    Ok(())
}
