# Run in the public client checkout, after both native Mac builds have been copied to dist.
[CmdletBinding()]
param([switch]$Draft, [string]$Sdk="D:\SDK\Android")
$ErrorActionPreference="Stop"
$PSNativeCommandUseErrorActionPreference=$true
Push-Location "$PSScriptRoot/.."
try {
    $version=(Select-String -Path apps/desktop/Cargo.toml -Pattern '^version="(\d+\.\d+\.\d+)"$').Matches.Groups[1].Value
    [xml]$manifest=Get-Content apps/android/AndroidManifest.xml -Raw
    if (!$version -or $manifest.manifest.versionName -ne $version -or
        !(Select-String -Path apps/android/Cargo.toml -SimpleMatch ('version="'+$version+'"'))) {
        throw "Align desktop, Android Cargo and AndroidManifest versions first"
    }
    if ($Draft -and !$env:GDESK_KEYSTORE) {throw "Release keystore required for a draft"}
    if ($Draft -and (git status --porcelain)) {throw "Commit and push the release checkout first"}
    & ./deploy/windows/build.ps1
    & ./apps/android/build.ps1 -Sdk $Sdk
    # The Windows build already produces a ZIP containing GDesk.exe.
    Copy-Item dist/GDesk-Android.apk dist/GDesk-Android-arm64.apk
    $assets=@('dist/GDesk-Windows-x64.zip','dist/GDesk-Android-arm64.apk')
    foreach ($arch in 'arm64','x64') {
        $path="dist/GDesk-macOS-$arch.zip"
        if (!(Test-Path $path)) {
            if ($Draft) {throw "Missing $path"}
            Write-Warning "Missing $path"
            continue
        }
        $zip=[IO.Compression.ZipFile]::OpenRead((Resolve-Path $path))
        try {
            $reader=[IO.StreamReader]::new($zip.GetEntry("GDesk.app/Contents/Info.plist").Open())
            try {$info=$reader.ReadToEnd()} finally {$reader.Dispose()}
            if (!$info.Contains("<key>CFBundleShortVersionString</key><string>$version</string>")) {throw "$path version mismatch"}
        } finally {$zip.Dispose()}
        $assets+=$path
    }
    Get-FileHash -Path $assets -Algorithm SHA256 | ForEach-Object {
        $_.Hash.ToLowerInvariant()+"  "+(Split-Path $_.Path -Leaf)
    } | Set-Content dist/SHA256SUMS -Encoding ascii
    if ($Draft) {
        $commit=git rev-parse HEAD
        gh release create "v$version" @assets dist/SHA256SUMS --repo firmme/gdesk-client --target $commit --draft --generate-notes --title "GDesk v$version"
    }
} finally {Pop-Location}
