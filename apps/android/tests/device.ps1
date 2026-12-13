param([string]$Sdk="D:\SDK\Android")
$ErrorActionPreference="Stop"
$PSNativeCommandUseErrorActionPreference=$true
$bt="$Sdk/build-tools/35.0.0"
if (!(Test-Path $bt)) { $bt="$Sdk/android-15" }
$platform="$Sdk/platforms/android-35/android.jar"
if (!(Test-Path $platform)) { $platform="$Sdk/android-35/android.jar" }
$work="$PSScriptRoot/../../../target/android-device"
New-Item -ItemType Directory -Force "$work/classes","$work/assets" | Out-Null
Push-Location $work
try {
    ffmpeg -loglevel error -y -f lavfi -i testsrc2=s=1280x720:r=30 -frames:v 1 -c:v libx264 -tune zerolatency -f h264 assets/frame.avc
    javac -encoding UTF-8 -source 8 -target 8 -Xlint:-options -bootclasspath "$bt/core-lambda-stubs.jar;$platform" -d classes "$PSScriptRoot/DeviceTest.java"
    jar cf test.jar -C classes .
    java -cp "$bt/lib/d8.jar" com.android.tools.r8.D8 --min-api 28 --lib $platform --output . test.jar
    & "$bt/aapt2.exe" link -I $platform --manifest "$PSScriptRoot/AndroidManifest.xml" -A assets -o unsigned.apk
    jar uf unsigned.apk classes.dex
    & "$bt/zipalign.exe" -f 4 unsigned.apk aligned.apk
    java -jar "$bt/lib/apksigner.jar" sign --ks "$HOME/.android/udphole-debug.jks" --ks-pass pass:android --out test.apk aligned.apk
    adb install --no-incremental --user current -r test.apk
    try {
        $result=adb shell am instrument -w fun.gblg.udphole.test/fun.gblg.udphole.DeviceTest
        $result
        if (!($result -match 'result=PASS')) { throw "Device test failed" }
    } finally {
        adb shell pm uninstall --user current fun.gblg.udphole.test
        adb shell am start -W -n fun.gblg.udphole/.Main
    }
} finally { Pop-Location }
