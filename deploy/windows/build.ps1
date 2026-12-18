param([string]$OutputDir = 'dist')
$ErrorActionPreference='Stop'
Push-Location "$PSScriptRoot/../.."
try {
 $env:Path="D:\Apps\CLion\bin\cmake\win\x64\bin;D:\Apps\CLion\bin\ninja\win\x64;D:\Apps\CLion\bin\mingw\bin;$env:Path"
 $env:CMAKE_GENERATOR='Ninja'
 $env:CMAKE_POLICY_VERSION_MINIMUM='3.5'
 cargo build -p gdesk-desktop --release --locked
 if($LASTEXITCODE -ne 0){throw 'Build failed'}
 New-Item -Type Directory -Force -Path $OutputDir | Out-Null
 $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
 $exe = Join-Path $targetDir "release/gdesk-desktop.exe"
 # The updater ships one executable. A compiler runtime DLL must not leak in.
 $imports = & objdump.exe -p $exe
 if($LASTEXITCODE -ne 0 -or !($imports -match 'DLL Name:')) { throw 'Cannot verify GDesk.exe DLL imports' }
 $unexpected = $imports | Select-String -Pattern 'DLL Name:\s+(?:lib.*|vcruntime.*|msvcp.*|concrt.*)\.dll\s*$'
 if($unexpected) { throw "GDesk.exe needs an external runtime: $($unexpected -join ', ')" }
 $packagedExe = Join-Path $OutputDir 'GDesk.exe'
 $archive = Join-Path $OutputDir 'GDesk-Windows-x64.zip'
 Copy-Item -LiteralPath $exe -Destination $packagedExe
 $buildPath = $env:Path
 try {
  $env:Path = "$env:SystemRoot\System32;$env:SystemRoot"
  $smoke = Start-Process -FilePath (Resolve-Path -LiteralPath $packagedExe).Path -ArgumentList '--version' -WindowStyle Hidden -PassThru
  if(!$smoke.WaitForExit(10000)){
   $smoke.Kill()
   throw 'GDesk.exe startup check timed out'
  }
  if($smoke.ExitCode -ne 0){ throw "GDesk.exe failed to start without the compiler on PATH: $($smoke.ExitCode)" }
 } finally { $env:Path = $buildPath }
 Compress-Archive -LiteralPath $packagedExe -DestinationPath $archive -CompressionLevel Optimal -Force
 Get-FileHash -LiteralPath $packagedExe,$archive
} finally {Pop-Location}
