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
    timeout(Duration::from_secs(2), async {
        while !layout.activation_ready() { tokio::time::sleep(Duration::from_millis(30)).await; }
    }).await.map_err(|_| anyhow::anyhow!("Fixture did not acquire input focus"))?;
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
            false,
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

// Actual Chrome application with an isolated empty profile, not a synthetic
// native window. The user explicitly authorizes the separate acceptance app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a separately authorized acceptance app on a real Mac"]
async fn native_real_chrome_acceptance() -> Result<()> {
    use core_graphics::display::CGDisplay;
    anyhow::ensure!(crate::service::accessibility(), "Acceptance app Accessibility not granted");
    anyhow::ensure!(crate::service::screen_access(), "Acceptance app Screen Recording not granted");
    let mut before = CGDisplay::active_displays().map_err(|e|anyhow::anyhow!("active displays error {e}"))?;
    before.sort();
    let temp = tempfile::tempdir()?;
    let page = temp.path().join("acceptance.html");
    std::fs::write(&page, "<!doctype html><title>GDesk Real Acceptance</title><body style='background:white;color:black'><h1>GDesk Real Acceptance</h1>")?;
    let mut cmd=Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
    let child = cmd.arg(format!("--user-data-dir={}",temp.path().join("profile").display()))
        .args(["--no-first-run","--no-default-browser-check","--disable-background-networking","--new-window"])
        .arg(format!("file://{}",page.display())).kill_on_drop(true)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
    let pid=child.id().ok_or_else(||anyhow::anyhow!("Chrome process has no id"))?;
    let find=||async {
        for _ in 0..50 {
            if let Some(w)=app_windows().await?.into_iter().find(|w|w.pid==pid && w.title.contains("GDesk Real Acceptance")){
                return Ok::<_,anyhow::Error>(w);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("real isolated Chrome window unavailable")
    };
    let root=find().await?;
    let started=unsafe{uh_app_process_start(pid as i32)};
    let mut original=[0.;4];let mut original_display=0;let mut minimized=false;
    let mut snapshot_ok=false;
    for _ in 0..30 {
        if unsafe{gd_window_snapshot(root.id as _,pid as _,started,&mut original,&mut original_display,&mut minimized)}{snapshot_ok=true;break;}
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::ensure!(snapshot_ok,"cannot snapshot real Chrome placement: desktop={:?}",app_desktop_state());
    println!("REAL Chrome initial size {}x{}; active displays {}",root.width,root.height,before.len());
    // iPhone 17 at the automatic 200% remote display scale.
    let portrait=Viewport { width:603, height:1311, width_px:Some(1206), height_px:Some(2622), density_dpi:Some(320) };
    let landscape=Viewport { width:1311, height:603, width_px:Some(2622), height_px:Some(1206), density_dpi:Some(320) };
    let mut layout=AppLayout::new(&root,Some(portrait));
    let display=layout.display();
    anyhow::ensure!(display!=0,"virtual display unavailable (reason {})",layout.creation_error);
    let safe = Viewport { height:1167, height_px:Some(2334), ..portrait };
    for (label,v) in [("portrait",portrait),("safe-area",safe),("landscape",landscape),("portrait-again",portrait),
                      ("logical-portrait",Viewport::logical(390,844)),("logical-landscape",Viewport::logical(844,390))] {
        let w=layout.prepare(true,Some(v)).await?;
        timeout(Duration::from_secs(2), async {
            while !layout.activation_ready() { tokio::time::sleep(Duration::from_millis(30)).await; }
        }).await.map_err(|_| anyhow::anyhow!("Chrome did not acquire input focus"))?;
        let [sw,sh]=layout.screen_size();
        let fit=(w.width as f64/sw as f64)*(w.height as f64/sh as f64);
        println!("REAL Chrome {label}: window={}x{} screen={}x{} coverage={:.1}%",w.width,w.height,sw,sh,fit*100.);
        anyhow::ensure!((sw>sh)==(v.width>v.height),"requested orientation not applied");
        let aspect_err=((sw as f64/sh as f64)/(v.width as f64/v.height as f64)-1.).abs();
        println!("REAL Chrome {label} requested aspect error={:.2}%",aspect_err*100.);
        anyhow::ensure!(aspect_err<=0.08,"virtual display aspect differs significantly from requested controller");
        anyhow::ensure!(unsafe{gd_virtual_contains(display,w.id as _,pid as _)},"real Chrome not completely within virtual screen");
        anyhow::ensure!(fit>=0.86,"real Chrome leaves excessive work area");
        let cap_w=sw.min(1280) as usize & !1;
        let cap_h=((cap_w as u32 * sh)/sw).max(2) as usize & !1;
        let (frames,mut rx)=watch::channel((Instant::now(),Arc::new(Vec::new())));
        let (failed,mut error)=watch::channel(None);
        let output=Box::new(Output{probe:None,size:(cap_w,cap_h),color:ColorMode::True,frames,failed,verified:Default::default(),audio:None,scratch:Mutex::new(Vec::new())});
        let stream=Stream(unsafe{uh_start_window(Box::into_raw(output).cast(),w.id as _,pid as _,cap_w as _,cap_h as _,30,display,false)});
        tokio::select! {
            _=error.changed()=>anyhow::bail!("real Chrome capture failed"),
            res=timeout(Duration::from_secs(6),rx.changed())=>res??,
        }
        let len=rx.borrow().1.len();
        anyhow::ensure!(len==cap_w*cap_h*3/2,"incomplete real Chrome frame");
        println!("REAL Chrome {label} captured frame {}x{} NV12={len}",cap_w,cap_h);
        drop(stream);
    }
    drop(layout);
    let mut restored=false;
    for _ in 0..30 {
        let w=find().await?;
        let mut current=[0.;4];let mut current_display=0;let mut current_minimized=false;
        let snapshot=unsafe{gd_window_snapshot(root.id as _,pid as _,started,&mut current,&mut current_display,&mut current_minimized)};
        let mut active=CGDisplay::active_displays().map_err(|e|anyhow::anyhow!("active displays error {e}"))?;
        active.sort();
        if snapshot && (w.width,w.height)==(root.width,root.height)
            && original.iter().zip(current).all(|(a,b)|(a-b).abs()<1.)
            && original_display==current_display && minimized==current_minimized && active==before {
            restored=true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::ensure!(restored,"real Chrome original window dimensions or active topology not restored");
    println!("REAL Chrome original position, dimensions, display identity and exact display topology restored");
    drop(child);
    Ok(())
}

// Two real Chrome document windows from a disposable profile, repeated hot
// switches on one virtual display. Validate the visible content (not merely
// a nonempty wallpaper frame) and exact restoration after each switch.
#[tokio::test(flavor="multi_thread",worker_threads=2)]
#[ignore="requires authorized acceptance app and real Chrome"]
async fn native_real_chrome_hot_switch_roundtrip() -> Result<()> {
    use core_graphics::display::CGDisplay;
    anyhow::ensure!(crate::service::accessibility(),"Acceptance app Accessibility not granted");
    anyhow::ensure!(crate::service::screen_access(),"Acceptance app Screen Recording not granted");
    let mut before=CGDisplay::active_displays().map_err(|e|anyhow::anyhow!("display error {e}"))?;before.sort();
    let temp=tempfile::tempdir()?;
    let profile_path=temp.path().join("profile");
    let a=temp.path().join("a.html");let b=temp.path().join("b.html");
    std::fs::write(&a,"<!doctype html><title>GDesk Hot A</title><style>html,body{margin:0;width:100%;height:100%;background:#00ff00}</style>")?;
    std::fs::write(&b,"<!doctype html><title>GDesk Hot B</title><style>html,body{margin:0;width:100%;height:100%;background:#ff00ff}</style>")?;
    let launch=|path:&std::path::Path| {
        let mut cmd=Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
        cmd.arg(format!("--user-data-dir={}",profile_path.display())).args(["--no-first-run","--no-default-browser-check","--disable-background-networking","--new-window"]).arg(format!("file://{}",path.display())).kill_on_drop(true).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        cmd.spawn()
    };
    let child=launch(&a)?;
    let pid=child.id().ok_or_else(||anyhow::anyhow!("Chrome pid unavailable"))?;
    async fn find(pid:u32,title:&str)->Result<protocol::app_window::AppWindow>{
        for _ in 0..70{
            if let Some(w)=app_windows().await?.into_iter().find(|w|w.pid==pid&&w.title.contains(title)){return Ok(w)}
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("real Chrome document unavailable: {title}")
    }
    let first=find(pid,"GDesk Hot A").await?;
    let _second=launch(&b)?;
    let second=find(pid,"GDesk Hot B").await?;
    let started=unsafe{uh_app_process_start(pid as i32)};
    async fn snapshot(id:u32,pid:i32,started:u64)->Result<Placement>{
        for _ in 0..30 {
            if let Some(p)=Placement::read(id,pid,started){return Ok(p)}
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("snapshot unavailable: window={id}, process identity valid={}, desktop={:?}",started!=0,app_desktop_state())
    }
    let original_a=snapshot(first.id as u32,pid as i32,started).await?;
    let original_b=snapshot(second.id as u32,pid as i32,started).await?;
    let v=Viewport::logical(1000,720);
    let mut layout=AppLayout::new(&first,Some(v));
    let display=layout.display();anyhow::ensure!(display!=0,"virtual display unavailable");
    for attempt in 0..8 {
        let (target,original,is_green)=if attempt%2==0{(&first,&original_a,true)}else{(&second,&original_b,false)};
        if attempt>0{layout.retarget(target);}
        let active=layout.prepare(true,Some(v)).await?;
        anyhow::ensure!(layout.display()==display && unsafe{gd_virtual_contains(display,active.id as _,pid as _)},"wrong display on switch {attempt}");
        let [sw,sh]=layout.screen_size();
        let w=640usize;let h=(640*sh as usize/sw as usize).max(2)&!1;
        let (frames,mut rx)=watch::channel((Instant::now(),Arc::new(Vec::new())));
        let (failed,mut error)=watch::channel(None);
        let output=Box::new(Output{probe:None,size:(w,h),color:ColorMode::True,frames,failed,verified:Default::default(),audio:None,scratch:Mutex::new(Vec::new())});
        let stream=Stream(unsafe{uh_start_window(Box::into_raw(output).cast(),active.id as _,pid as _,w,h,30,display,false)});
        timeout(Duration::from_secs(5),async{
            loop{
                tokio::select!{
                    _=error.changed()=>anyhow::bail!("SCK failed during switch {attempt}"),
                    res=rx.changed()=>res?,
                }
                let packet=rx.borrow();
                if packet.1.len()!=w*h*3/2{continue}
                // Green and magenta have opposite NV12 chroma in the center.
                let at=w*h+(h/4)*w+(w/2&!1);
                let (u,v)=(packet.1[at],packet.1[at+1]);
                if (is_green && u<100&&v<100)||(!is_green&&u>150&&v>150){return Ok::<_,anyhow::Error>(());}
            }
        }).await??;
        drop(stream);
        anyhow::ensure!(layout.restore(),"layout restore failed on switch {attempt}");
        let restored=Placement::read(target.id as u32,pid as i32,started).ok_or_else(||anyhow::anyhow!("window vanished after switch"))?;
        anyhow::ensure!(restored.display==original.display&&restored.minimized==original.minimized&&restored.original.iter().zip(original.original).all(|(a,b)|(a-b).abs()<=1.),"window did not return to original layout after switch {attempt}");
        println!("REAL Chrome hot switch {}/8 correct-color frame and exact placement restored",attempt+1);
    }
    drop(layout);
    let mut after=CGDisplay::active_displays().map_err(|e|anyhow::anyhow!("display error {e}"))?;after.sort();
    // WindowServer can remove a virtual screen asynchronously.
    for _ in 0..30 {if after==before{break;}tokio::time::sleep(Duration::from_millis(100)).await;after=CGDisplay::active_displays().map_err(|e|anyhow::anyhow!("display error {e}"))?;after.sort();}
    anyhow::ensure!(after==before,"virtual output not removed");
    drop(child);
    Ok(())
}

#[test]
#[ignore = "requires authorized macOS accessibility; toggles and restores the user's existing Dock preference"]
fn native_dock_shortcut_and_privacy_preflight() -> Result<()> {
    unsafe extern "C" { fn CGPreflightListenEventAccess()->bool; }
    println!("REAL privacy Input Monitoring granted={}",unsafe{CGPreflightListenEventAccess()});
    anyhow::ensure!(crate::service::accessibility(),"candidate Accessibility not granted");
    fn dock_state()->Option<bool>{
        let result=std::process::Command::new("/usr/bin/defaults").args(["read","com.apple.dock","autohide"]).output().ok()?;
        if !result.status.success() {return Some(false);}
        match String::from_utf8_lossy(&result.stdout).trim() {"1"|"true"=>Some(true),"0"|"false"=>Some(false),_=>None}
    }
    fn toggle(){
        let (worker,_,_)=InputWorker::spawn();
        for (key,down) in [(18,true),(91,true),(68,true),(68,false),(91,false),(18,false)] {
            worker.send(InputCmd::Action(Action::Key(key,down)));
            std::thread::sleep(Duration::from_millis(15));
        }
        drop(worker);
    }
    let before=dock_state().ok_or_else(||anyhow::anyhow!("cannot determine initial Dock state"))?;
    toggle();
    let mut changed=false;
    for _ in 0..30 {if dock_state()==Some(!before){changed=true;break;}std::thread::sleep(Duration::from_millis(100));}
    anyhow::ensure!(changed,"native Option-Command-D did not confirm a Dock toggle");
    toggle();
    for _ in 0..30 {if dock_state()==Some(before){println!("REAL native Dock shortcut toggled and restored prior state={before}");return Ok(());}std::thread::sleep(Duration::from_millis(100));}
    anyhow::bail!("Dock state was changed, but restoration could not be verified; user may need to toggle once")
}

/// Real installed application (not an AppKit fixture). Select only an
/// explicitly named test window, and always restore its original placement.
#[tokio::test(flavor="multi_thread",worker_threads=2)]
#[ignore="requires an unlocked Mac, existing real test window and AX authority"]
async fn real_window_layout_diagnosis()->Result<()> {
    let title=std::env::var("GDESK_REAL_WINDOW_QA_TITLE")?;
    let title2=std::env::var("GDESK_REAL_WINDOW_QA_TITLE2").ok();
    let viewport=Some(Viewport::logical(630,1348));
    let all=app_windows().await?;
    let first=all.iter().find(|w|w.title.contains(&title)).cloned().ok_or_else(||anyhow::anyhow!("named real test window not found"))?;
    let second=title2.as_ref().and_then(|title|all.iter().find(|w|w.title.contains(title)).cloned());
    let mut layout=AppLayout::new(&first,viewport);
    for i in 0..if second.is_some(){6}else{1} {
        let w=if i%2==0{&first}else{second.as_ref().unwrap()};
        if i>0 {
            if layout.display()==0{layout=AppLayout::new(w,viewport)}else{layout.retarget(w)}
        }
        let started=Instant::now();
        let res=layout.prepare_selected(w,viewport).await;
        eprintln!("real layout {i} result={res:?} duration={:?} mode={:?} display={} state changed={} detached={} original={:?} applied={:?}",started.elapsed(),layout.mode,layout.display(),layout.state.changed,layout.state.detached,layout.state.original,layout.state.applied);
        eprintln!("current AX placement={:?}",Placement::read(w.id as u32,w.pid as i32,layout.started).map(|p|p.original));
        let ok=layout.restore();eprintln!("rollback={ok} kept display={}",layout.display());
        assert!(ok,"real window rollback failed");
        res?;
    }
    Ok(())
}

/// The real installed test document is moved to an owned virtual screen.
/// Exercise exactly the same scoped pointer input used by remote clients.
#[tokio::test(flavor="multi_thread",worker_threads=2)]
#[ignore="requires an authorized real test document and writes three screenshots to a QA directory"]
async fn real_single_app_dock_autohide()->Result<()> {
    let title=std::env::var("GDESK_REAL_WINDOW_QA_TITLE")?;
    let title2=std::env::var("GDESK_REAL_WINDOW_QA_TITLE2")?;
    let out=std::path::PathBuf::from(std::env::var("GDESK_DOCK_QA_DIR")?);
    std::fs::create_dir_all(&out)?;
    let all=app_windows().await?;
    let first=all.iter().find(|w|w.title.contains(&title)).cloned().ok_or_else(||anyhow::anyhow!("first actual test document not found"))?;
    let second=all.iter().find(|w|w.title.contains(&title2)).cloned().ok_or_else(||anyhow::anyhow!("second actual test document not found"))?;
    let original=dock::read();
    let topology=CGDisplay::active_displays().unwrap();
    let viewport=Some(Viewport::logical(630,1348));
    let mut layout=AppLayout::new(&first,viewport);
    let active=layout.prepare_selected(&first,viewport).await?;
    let display=layout.display();
    anyhow::ensure!(dock::read()==Some(true),"Dock must be auto-hidden for the virtual display");
    let mut input=WindowInput::new(&active);input.set_display(display);
    anyhow::ensure!(input.foreground(),"real app did not activate");
    let screen=CGDisplay::new(display).bounds();
    let capture=|name:&str|->Result<()> {
        let p=out.join(format!("{name}.png"));
        let status=std::process::Command::new("/usr/sbin/screencapture").args(["-x","-D","2"]).arg(&p).status()?;
        anyhow::ensure!(status.success(),"screencapture failed");
        let image=image::open(p)?;
        anyhow::ensure!((image.width() as f64/screen.size.width-image.height() as f64/screen.size.height).abs()<0.05,"capture is not the owned virtual display");
        Ok(())
    };
    let pos=|seq,y|Position{seq,relative:false,x:32768,y};
    input.apply(Action::Move(pos(1,32768)));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    capture("center-before")?;
    for n in 2..=16 {
        input.apply(Action::Move(pos(n,65535)));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    capture("edge-dock-shown")?;
    input.apply(Action::Move(pos(17,32768)));
    tokio::time::sleep(Duration::from_millis(1400)).await;
    capture("center-after")?;
    let before=image::open(out.join("center-before.png"))?.to_rgb8();
    let shown=image::open(out.join("edge-dock-shown.png"))?.to_rgb8();
    let after=image::open(out.join("center-after.png"))?.to_rgb8();
    let delta=|a:&image::RgbImage,b:&image::RgbImage|->f64 {
        let mut sum=0u64;let mut n=0u64;
        for y in a.height()*85/100..a.height(){for x in 0..a.width(){
            for c in 0..3{sum+=u64::from(a.get_pixel(x,y)[c].abs_diff(b.get_pixel(x,y)[c]));n+=1}
        }}
        sum as f64/n as f64
    };
    let appearance=delta(&before,&shown);let recovery=delta(&before,&after);
    eprintln!("Dock screenshot bottom-zone difference: appeared={appearance:.2}, after moving away={recovery:.2}");
    anyhow::ensure!(appearance>2.0 && recovery<appearance*0.35,"Dock did not visibly appear and disappear as expected");
    drop(input);
    // Hot-switch keeps the same virtual display and must not pulse Dock prefs.
    anyhow::ensure!(layout.restore(),"first document restore failed");
    anyhow::ensure!(dock::read()==Some(true),"Dock lease released during hot switch");
    layout.retarget(&second);layout.prepare_selected(&second,viewport).await?;
    anyhow::ensure!(layout.display()==display && dock::read()==Some(true),"hot switch did not reuse Dock lease");
    anyhow::ensure!(layout.restore(),"second document restore failed");
    drop(layout);
    anyhow::ensure!(dock::read()==original,"Dock preference not restored after session exit");
    tokio::time::sleep(Duration::from_millis(400)).await;
    anyhow::ensure!(CGDisplay::active_displays().unwrap()==topology,"display topology not restored");
    Ok(())
}

/// Same silicon, same real browser, same backing pixels and encoder. Keep the
/// temporary virtual monitor connected in all rounds (even the physical ones)
/// so the WindowServer topology and background display count remain constant.
#[tokio::test(flavor="multi_thread",worker_threads=4)]
#[ignore="interactive same-host physical/virtual benchmark, requires real Chrome, TCC and a native QA scroll helper"]
async fn real_matched_physical_virtual_capture_ab()->Result<()> {
    use core_graphics::display::CGDisplay;
    anyhow::ensure!(crate::service::accessibility()&&crate::service::screen_access(),"native permissions unavailable");
    let physical=CGDisplay::main().id;
    let p_mode=CGDisplay::new(physical).display_mode().ok_or_else(||anyhow::anyhow!("physical mode missing"))?;
    let (w,h)=(p_mode.width() as u32,p_mode.height() as u32);
    let (pw,ph)=(p_mode.pixel_width() as u32,p_mode.pixel_height() as u32);
    anyhow::ensure!(pw==2*w&&ph==2*h,"matching test requires 2x physical mode");
    let temp=tempfile::tempdir()?;
    let mut browser=Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
    browser.arg(format!("--user-data-dir={}",temp.path().join("profile").display()))
        .args(["--no-first-run","--no-default-browser-check","--disable-extensions","--new-window","https://www.apple.com.cn/mac/"])
        .kill_on_drop(true).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let child=browser.spawn()?;let pid=child.id().unwrap();
    let target=timeout(Duration::from_secs(22),async {
        loop {
            if let Some(window)=app_windows().await?.into_iter().find(|win|win.pid==pid && win.title.to_lowercase().contains("mac")){return Ok::<_,anyhow::Error>(window)}
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }).await??;
    eprintln!("AB actual Chrome page title={}",target.title);
    let started=unsafe{uh_app_process_start(pid as i32)};
    tokio::task::block_in_place(||unsafe{gd_activate_scoped_window(target.id as u32,pid as i32,started);});
    let original=timeout(Duration::from_secs(12),async{loop{if let Some(p)=Placement::read(target.id as u32,pid as i32,started){break p;}tokio::time::sleep(Duration::from_millis(160)).await;}}).await.map_err(|_|anyhow::anyhow!("browser AX snapshot unavailable"))?;
    let mut v=0;let mut reason=0;
    let handle=tokio::task::block_in_place(||unsafe{gd_virtual_create(w,h,220,&mut v,&mut reason)});
    anyhow::ensure!(!handle.is_null(),"could not create matched virtual display {reason}");
    let _screen=VirtualDisplay{handle,id:v,_dock:None};
    // WindowServer can return a nil CGDisplayMode inside its owning process,
    // while a separate process (as in the actual headless-owner architecture)
    // sees the real HiDPI mode. Verify independently before fixing both streams
    // to that exact shared backing size.
    let probe_helper=std::env::var("GDESK_AB_MODE_PROBE")?;
    let probe=std::process::Command::new(probe_helper).arg(v.to_string()).output()?;
    let observed=String::from_utf8_lossy(&probe.stdout);
    anyhow::ensure!(probe.status.success()&&observed.contains(&format!("id={v} {w}x{h} points {pw}x{ph} backing")),"virtual display did not advertise identical mode: {observed}");
    eprintln!("AB independently verified virtual: {observed}");
    let real=displays()?.into_iter().find(|d|d.index==physical).unwrap();
    let virtual_display=displays()?.into_iter().find(|d|d.index==v).unwrap();
    eprintln!("AB matched logical={w}x{h}, backing={pw}x{ph}, physical={physical},virtual={v}");
    tokio::time::sleep(Duration::from_secs(3)).await; // real webpage warmup before first recorded trial
    let secs=std::env::var("GDESK_AB_ROUND_SECONDS").ok().and_then(|s|s.parse::<u64>().ok()).unwrap_or(30).clamp(10,60);
    let scroll=std::env::var("GDESK_AB_SCROLL_HELPER")?;
    let mut reports=Vec::new();
    for (label,screen) in [("A1-physical",real),("B1-virtual",virtual_display),("B2-virtual",virtual_display),("A2-physical",real)] {
        let wanted=[screen.x as f64+10.,screen.y as f64+40.,w as f64-20.,h as f64-112.];
        tokio::task::block_in_place(||unsafe{gd_activate_scoped_window(target.id as u32,pid as i32,started);});
        let placed=tokio::task::block_in_place(||unsafe{gd_window_restore(target.id as u32,pid as i32,started,&wanted,screen.index,false)});
        anyhow::ensure!(placed,"{label} could not place exact matched browser rectangle");
        let current=Placement::read(target.id as u32,pid as i32,started).ok_or_else(||anyhow::anyhow!("window disappeared"))?;
        anyhow::ensure!(current.display==screen.index&&current.original.iter().zip(wanted).all(|(a,b)|(a-b).abs()<1.),"{label} browser geometry differed {:#?}",current.original);
        tokio::task::block_in_place(||unsafe{gd_activate_scoped_window(target.id as u32,pid as i32,started);});
        // Reset actual Chrome scrollbar using the platform's ordinary shortcut.
        let (keys,_,_)=InputWorker::spawn();
        for (key,down) in [(91,true),(38,true),(38,false),(91,false)]{keys.send(InputCmd::Action(Action::Key(key,down)));tokio::time::sleep(Duration::from_millis(25)).await;}
        drop(keys);
        tokio::time::sleep(Duration::from_millis(800)).await;
        let mode=Settings{size:11,fps:30,rate:10,hevc:true,fit:Some(Fit::viewport([pw,ph])),source_size:Some([w,h]),..Default::default()};
        let (ow,oh,_,_)=profile(mode);let (_a,_b,client,host)=crate::tests::pair().await?;
        let panel=PanelRef::default();let (delay,mut ack)=watch::channel(0u64);
        let check=async {
            timeout(Duration::from_secs(12),async{ack.changed().await}).await??;
            // Wait for the first complete native decoded frame before scrolling.
            timeout(Duration::from_secs(5),async{loop{if panel.lock().unwrap().decoded>0{break}tokio::time::sleep(Duration::from_millis(10)).await;}}).await?;
            let scroll_child=Command::new(&scroll).args([format!("{}",screen.x as f64+w as f64*0.55),format!("{}",screen.y as f64+h as f64*0.55),secs.to_string()]).kill_on_drop(true).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
            let start=Instant::now();let initial=panel.lock().unwrap().decoded;let mut last=initial;
            let mut last_frame=None;let mut ack_ms=Vec::new();let mut gaps=Vec::new();let mut signatures=0u64;let mut signature=None;
            let mut tick=tokio::time::interval(Duration::from_millis(4));tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut mbps=Vec::new();let mut next_stat=Instant::now();
            while start.elapsed()<Duration::from_secs(secs){
                tokio::select!{
                    result=ack.changed()=>{result?;ack_ms.push(*ack.borrow_and_update() as f64);}
                    _=tick.tick()=>{
                        let p=panel.lock().unwrap();
                        if p.decoded!=last {
                            if let Some(f)=p.frame.as_ref(){
                                anyhow::ensure!(f.size==[ow,oh],"encoded dimensions changed during trial");
                                if let Some(previous)=last_frame {gaps.push(f.decoded_at.duration_since(previous).as_secs_f64()*1000.);}
                                last_frame=Some(f.decoded_at);
                                // Sample actual decoded luma to distinguish visible content changes from idle duplicates.
                                let mut hash=0u64;for y in (32..oh-32).step_by((oh/32).max(1)){for x in (32..ow-32).step_by((ow/32).max(1)){hash=hash.wrapping_mul(1099511628211)^u64::from(f.data[y*ow+x]);}}
                                if signature!=Some(hash){signatures+=1;signature=Some(hash);}
                            }
                            last=p.decoded;
                        }
                        if Instant::now()>=next_stat {mbps.push(p.video.mbps);next_stat=Instant::now()+Duration::from_secs(1);}
                    }
                }
            }
            drop(scroll_child);
            let p=panel.lock().unwrap();let count=p.decoded-initial;let elapsed=start.elapsed().as_secs_f64();
            anyhow::ensure!(!p.video.software,"decoder fell back to software; not a matched test");
            anyhow::ensure!(count>30 && signatures>20,"actual webpage did not visibly change enough: {count}/{signatures}");
            let pct=|xs:&mut Vec<f64>,p:f64|->f64{xs.sort_by(|a,b|a.total_cmp(b));if xs.is_empty(){0.}else{xs[((xs.len()-1)as f64*p) as usize]}};
            let ack50=pct(&mut ack_ms,0.5);let ack95=pct(&mut ack_ms,0.95);let gap95=pct(&mut gaps,0.95);let maxgap=pct(&mut gaps,1.);let rate50=pct(&mut mbps,0.5);
            let report=format!("AB_RESULT {label} decoded={} changed={} elapsed={:.2} fps={:.2} ack_p50={:.1} ack_p95={:.1} gap_p95={:.1} maxgap={:.1} mbps_p50={:.2} ack_samples={}",count,signatures,elapsed,count as f64/elapsed,ack50,ack95,gap95,maxgap,rate50,ack_ms.len());
            eprintln!("{report}");Ok::<_,anyhow::Error>(report)
        };
        eprintln!("AB_BEGIN {label} {}x{} H265 30fps 10Mbps",ow,oh);
        let report=tokio::select!{r=capture(&host,mode,screen,ColorMode::True,&delay,None)=>{r?;anyhow::bail!("capture ended before benchmark")},r=super::render(&client,&panel)=>{r?;anyhow::bail!("decoder ended before benchmark")},r=timeout(Duration::from_secs(secs+22),check)=>r??};
        reports.push(report);
        drop(client);drop(host);tokio::time::sleep(Duration::from_millis(600)).await;
    }
    anyhow::ensure!(tokio::task::block_in_place(||original.restore()),"failed to restore test browser placement");
    drop(child);eprintln!("AB COMPLETE {} trials",reports.len());
    Ok(())
}
