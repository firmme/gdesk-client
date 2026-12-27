param([string]$Sdk="D:\SDK\Android", [switch]$Install, [switch]$DebugSigning)
$ErrorActionPreference="Stop"
$PSNativeCommandUseErrorActionPreference=$true
. "$PSScriptRoot/env.ps1" -Sdk $Sdk
$bt="$Sdk/build-tools/35.0.0"
if (!(Test-Path $bt)) { $bt="$Sdk/android-15" }
$platform="$Sdk/platforms/android-35/android.jar"
if (!(Test-Path $platform)) { $platform="$Sdk/android-35/android.jar" }
$root=(Resolve-Path "$PSScriptRoot/../..").Path
$work="$root/target/android-apk"
$apk = if ($DebugSigning) { "$root/dist/GDesk-Android-debug.apk" } else { "$root/dist/GDesk-Android-arm64.apk" }
$stagedApk = "$work/signed-$([guid]::NewGuid().ToString('N')).apk"
$releaseFingerprint = '7ed7a7f1be676d56337adf01a2f56e3438922786748d6b193ee2a91f49a49aea'
$localPassword = $null
if ($DebugSigning) {
    $key = "$HOME/.android/udphole-debug.jks"
} elseif ($env:GDESK_KEYSTORE -or $env:GDESK_STORE_PASSWORD -or $env:GDESK_KEY_PASSWORD -or $env:GDESK_KEY_ALIAS) {
    $key = $env:GDESK_KEYSTORE
    $keyAlias = $env:GDESK_KEY_ALIAS
    if (!$key -or !$env:GDESK_STORE_PASSWORD -or !$env:GDESK_KEY_PASSWORD -or !$keyAlias -or
        !(Test-Path -LiteralPath $key -PathType Leaf)) {
        throw "Incomplete Android release signing configuration. Set all four GDESK signing variables."
    }
} else {
    $signingDir = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'GDesk/signing'
    $key = Join-Path $signingDir 'android-release.p12'
    $passwordFile = Join-Path $signingDir 'android-release.dpapi'
    $keyAlias = 'gdesk-android-release'
    if (!(Test-Path -LiteralPath $key -PathType Leaf) -or !(Test-Path -LiteralPath $passwordFile -PathType Leaf)) {
        throw "GDesk Android release key is unavailable. Use the configured Windows account or set all four GDESK signing variables. Use -DebugSigning only for test APKs."
    }
    try {
        $localPassword = (Get-Content -LiteralPath $passwordFile -Raw).Trim() | ConvertTo-SecureString -ErrorAction Stop
    } catch {
        throw "Cannot unlock the Android release key with this Windows account. No debug APK was generated."
    }
}
if (Test-Path -LiteralPath $key) { $key = (Resolve-Path -LiteralPath $key).Path }
if (Test-Path -LiteralPath "$work/classes") { Remove-Item -LiteralPath "$work/classes" -Recurse -Force }
New-Item -ItemType Directory -Force "$work/lib/arm64-v8a","$work/classes","$root/dist","$HOME/.android" | Out-Null
Push-Location $root
try {
    cargo rustc --locked --release --target aarch64-linux-android -p gdesk-android --lib -- -C link-arg=-Wl,-z,max-page-size=16384
    if ($LASTEXITCODE -ne 0) { throw "Android Rust compilation failed" }
    Copy-Item target/aarch64-linux-android/release/libgdesk_android.so "$work/lib/arm64-v8a/"
    Set-Location $work
    $sources=(Get-ChildItem "$PSScriptRoot/java/*.java").FullName
    javac -encoding UTF-8 -source 8 -target 8 -Xlint:-options -bootclasspath "$bt/core-lambda-stubs.jar;$platform" -d classes @sources
    if ($LASTEXITCODE -ne 0) { throw "Android Java compilation failed" }
    jar cf app.jar -C classes .
    java -cp "$bt/lib/d8.jar" com.android.tools.r8.D8 --min-api 28 --lib $platform --output . app.jar
    New-Item -ItemType Directory -Force res/drawable-nodpi | Out-Null
    Copy-Item "$root/apps/desktop/assets/gdesk-original.png" res/drawable-nodpi/gdesk.png
    Copy-Item "$root/apps/ios/GDesk/Assets.xcassets/DeviceIcons.imageset/device-icons.png" res/drawable-nodpi/gdesk_device_icons.png
    Copy-Item "$PSScriptRoot/res/*" res/ -Recurse -Force
    & "$bt/aapt2.exe" compile --dir res -o icons.zip
    & "$bt/aapt2.exe" link icons.zip -I $platform --manifest "$PSScriptRoot/AndroidManifest.xml" -o unsigned.apk
    jar uf unsigned.apk classes.dex
    jar uf0 unsigned.apk lib/arm64-v8a/libgdesk_android.so
    & "$bt/zipalign.exe" -f -P 16 4 unsigned.apk aligned.apk
    if ($DebugSigning -and !(Test-Path -LiteralPath $key)) {
        keytool -genkeypair -keystore $key -alias androiddebugkey -storepass android -keypass android -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug"
    }
    if ($DebugSigning) {
        java -jar "$bt/lib/apksigner.jar" sign --ks $key --ks-pass pass:android --out $stagedApk aligned.apk
        java -jar "$bt/lib/apksigner.jar" verify $stagedApk
    } else {
        $storePassVar = 'GDESK_STORE_PASSWORD'
        $keyPassVar = 'GDESK_KEY_PASSWORD'
        if ($null -ne $localPassword) {
            $storePassVar = 'GDESK_LOCAL_APKSIGNER_' + [guid]::NewGuid().ToString('N')
            $keyPassVar = $storePassVar
        }
        try {
            if ($null -ne $localPassword) {
                [Environment]::SetEnvironmentVariable($storePassVar, [Net.NetworkCredential]::new('', $localPassword).Password, 'Process')
            }
            java -jar "$bt/lib/apksigner.jar" sign --ks $key --ks-key-alias $keyAlias --ks-pass "env:$storePassVar" --key-pass "env:$keyPassVar" --out $stagedApk aligned.apk
        } finally {
            if ($null -ne $localPassword) {
                [Environment]::SetEnvironmentVariable($storePassVar, $null, 'Process')
            }
        }
        $certificates = java -jar "$bt/lib/apksigner.jar" verify --print-certs $stagedApk
        $signers = [regex]::Matches(($certificates -join "`n"), '(?im)^Signer #\d+ certificate SHA-256 digest:\s*([0-9a-f]{64})\s*$')
        if ($signers.Count -ne 1 -or $signers[0].Groups[1].Value -ne $releaseFingerprint) {
            throw "APK signer does not match the published GDesk Android signing certificate."
        }
    }
    Move-Item -LiteralPath $stagedApk -Destination $apk -Force
    Get-FileHash $apk
    if ($Install) {
        adb install --no-incremental --user current -r $apk
        adb shell am start -W -n fun.gblg.udphole/.Main
    }
} finally {
    if ($null -ne $localPassword) { $localPassword.Dispose() }
    if (Test-Path -LiteralPath $stagedApk) { Remove-Item -LiteralPath $stagedApk -Force }
    Pop-Location
}
