$ErrorActionPreference='Stop'
Push-Location "$PSScriptRoot/../.."
try {
 $env:Path="D:\Apps\CLion\bin\cmake\win\x64\bin;D:\Apps\CLion\bin\ninja\win\x64;D:\Apps\CLion\bin\mingw\bin;$env:Path"
 $env:CMAKE_GENERATOR='Ninja'
 $env:CMAKE_POLICY_VERSION_MINIMUM='3.5'
 cargo build -p gdesk-desktop --release --locked
 if($LASTEXITCODE -ne 0){throw 'Build failed'}
 New-Item -Type Directory -Force dist | Out-Null
 $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
 Copy-Item (Join-Path $targetDir "release/gdesk-desktop.exe") dist/GDesk.exe
 Compress-Archive -LiteralPath dist/GDesk.exe -DestinationPath dist/GDesk-Windows-x64.zip -CompressionLevel Optimal -Force
 Get-FileHash dist/GDesk.exe,dist/GDesk-Windows-x64.zip
} finally {Pop-Location}
