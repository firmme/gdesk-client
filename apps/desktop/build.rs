fn main() {
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => {
            windows_resources();
            println!("cargo:rerun-if-changed=src/touchpad_win.cpp");
            let mut touchpad = cc::Build::new();
            touchpad.cpp(true).file("src/touchpad_win.cpp");
            if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
                // The shim uses the Win32 heap and C math; don't add a DLL dependency.
                touchpad.cpp_link_stdlib(None).flag("-fno-exceptions");
            }
            touchpad.compile("gdesk_touchpad");
            println!("cargo:rustc-link-lib=ole32");
            println!("cargo:rustc-link-lib=comctl32");
        }
        Ok("macos") => macos_capture(),
        _ => {}
    }
}

fn macos_capture() {
    println!("cargo:rerun-if-changed=src/macos/chrome.m");
    println!("cargo:rerun-if-changed=src/macos/audio_tap.m");
    println!("cargo:rerun-if-changed=src/macos/capture.m");
    println!("cargo:rerun-if-changed=src/macos/cursor.m");
    println!("cargo:rerun-if-changed=src/macos/port_notice.m");
    println!("cargo:rerun-if-changed=src/macos/background_tray.m");
    println!("cargo:rerun-if-changed=src/macos/virtual_display.h");
    cc::Build::new()
        .file("src/macos/chrome.m")
        .file("src/macos/capture.m")
        .file("src/macos/cursor.m")
        .file("src/macos/audio_tap.m")
        .file("src/macos/port_notice.m")
        .file("src/macos/background_tray.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("uhcapture");
    for framework in [
        "IOKit",
        "ScreenCaptureKit",
        "CoreAudio",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "ApplicationServices",
        "AppKit",
        "UserNotifications",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

// Link a real PE icon and version resource for Explorer, not just the runtime window icon.
fn windows_resources() {
    use std::{env, fs, path::PathBuf, process::Command};

    println!("cargo:rerun-if-changed=assets/gdesk.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=RC");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let assets = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest")).join("assets");
    let rc = out.join("gdesk.rc");
    let manifest = out.join("gdesk.manifest");
    fs::write(
        &manifest,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#,
    )
    .expect("write Windows manifest");
    let manifest_rc = manifest.to_string_lossy().replace('\\', "\\\\");
    let version = env::var("CARGO_PKG_VERSION").expect("package version");
    let v = format!(
        "{},{},{},0",
        env::var("CARGO_PKG_VERSION_MAJOR").unwrap(),
        env::var("CARGO_PKG_VERSION_MINOR").unwrap(),
        env::var("CARGO_PKG_VERSION_PATCH").unwrap()
    );
    fs::write(
        &rc,
        format!(
            r#"
1 ICON "gdesk.ico"
1 24 "{manifest_rc}"
1 VERSIONINFO
FILEVERSION {v}
PRODUCTVERSION {v}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0
FILEOS 0x40004L
FILETYPE 1
FILESUBTYPE 0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "GDesk Remote Desktop\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "GDesk\0"
            VALUE "OriginalFilename", "GDesk.exe\0"
            VALUE "ProductName", "GDesk\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )
    .expect("write Windows resources");

    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let resource = out.join(if msvc { "gdesk.res" } else { "gdesk.o" });
    let mut cmd = if msvc {
        let mut cmd = Command::new(env::var_os("RC").unwrap_or_else(|| "rc.exe".into()));
        let mut output = std::ffi::OsString::from("/fo");
        output.push(&resource);
        cmd.arg("/nologo").arg(output).arg(&rc);
        cmd
    } else {
        let mut cmd = Command::new(env::var_os("WINDRES").unwrap_or_else(|| "windres".into()));
        cmd.args(["-O", "coff", "-i"])
            .arg(&rc)
            .arg("-o")
            .arg(&resource);
        cmd
    };
    let status = cmd
        .current_dir(assets)
        .status()
        .expect("start Windows resource compiler");
    assert!(
        status.success(),
        "GDesk Windows resource compilation failed"
    );
    println!(
        "cargo:rustc-link-arg-bin=gdesk-desktop={}",
        resource.display()
    );
}
