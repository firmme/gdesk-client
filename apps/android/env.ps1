param($Sdk="D:\SDK\Android")
$bin="$Sdk\android-ndk-r27c\toolchains\llvm\prebuilt\windows-x86_64\bin"
if (!(Test-Path $bin)) { $bin="$Sdk\ndk\27.2.12479018\toolchains\llvm\prebuilt\windows-x86_64\bin" }
$env:CC_aarch64_linux_android="$bin\aarch64-linux-android28-clang.cmd"
$env:AR_aarch64_linux_android="$bin\llvm-ar.exe"
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$env:CC_aarch64_linux_android
