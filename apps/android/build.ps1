param([string]$Sdk="D:\SDK\Android", [switch]$Install)
$ErrorActionPreference="Stop"
$PSNativeCommandUseErrorActionPreference=$true
. "$PSScriptRoot/env.ps1" -Sdk $Sdk
$bt="$Sdk/build-tools/35.0.0"
if (!(Test-Path $bt)) { $bt="$Sdk/android-15" }
$platform="$Sdk/platforms/android-35/android.jar"
if (!(Test-Path $platform)) { $platform="$Sdk/android-35/android.jar" }
$root=(Resolve-Path "$PSScriptRoot/../..").Path
$work="$root/target/android-apk"
$apk="$root/dist/GDesk-Android.apk"
$releaseSigning = [bool]$env:GDESK_KEYSTORE
$key = if ($releaseSigning) { $env:GDESK_KEYSTORE } else { "$HOME/.android/udphole-debug.jks" }
if ($releaseSigning -and (!(Test-Path -LiteralPath $key) -or !$env:GDESK_STORE_PASSWORD -or !$env:GDESK_KEY_PASSWORD -or !$env:GDESK_KEY_ALIAS)) {
    throw "Missing Android signing configuration"
}
New-Item -ItemType Directory -Force "$work/lib/arm64-v8a","$work/classes","$root/dist","$HOME/.android" | Out-Null
Push-Location $root
try {
    cargo rustc --locked --release --target aarch64-linux-android -p gdesk-android --lib -- -C link-arg=-Wl,-z,max-page-size=16384
    Copy-Item target/aarch64-linux-android/release/libgdesk_android.so "$work/lib/arm64-v8a/"
    Set-Location $work
    $sources=(Get-ChildItem "$PSScriptRoot/java/*.java").FullName
    javac -encoding UTF-8 -source 8 -target 8 -Xlint:-options -bootclasspath "$bt/core-lambda-stubs.jar;$platform" -d classes @sources
    jar cf app.jar -C classes .
    java -cp "$bt/lib/d8.jar" com.android.tools.r8.D8 --min-api 28 --lib $platform --output . app.jar
    New-Item -ItemType Directory -Force res/drawable-nodpi | Out-Null
    Copy-Item "$root/apps/desktop/assets/gdesk-original.png" res/drawable-nodpi/gdesk.png
    & "$bt/aapt2.exe" compile --dir res -o icons.zip
    & "$bt/aapt2.exe" link icons.zip -I $platform --manifest "$PSScriptRoot/AndroidManifest.xml" -o unsigned.apk
    jar uf unsigned.apk classes.dex lib/arm64-v8a/libgdesk_android.so
    & "$bt/zipalign.exe" -f -P 16 4 unsigned.apk aligned.apk
    if (!$releaseSigning -and !(Test-Path $key)) {
        keytool -genkeypair -keystore $key -alias androiddebugkey -storepass android -keypass android -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug"
    }
    if ($releaseSigning) {
        java -jar "$bt/lib/apksigner.jar" sign --ks $key --ks-key-alias $env:GDESK_KEY_ALIAS --ks-pass env:GDESK_STORE_PASSWORD --key-pass env:GDESK_KEY_PASSWORD --out $apk aligned.apk
    } else {
        java -jar "$bt/lib/apksigner.jar" sign --ks $key --ks-pass pass:android --out $apk aligned.apk
    }
    java -jar "$bt/lib/apksigner.jar" verify $apk
    Get-FileHash $apk
    if ($Install) {
        adb install --no-incremental --user current -r $apk
        adb shell am start -W -n fun.gblg.udphole/.Main
    }
} finally { Pop-Location }
