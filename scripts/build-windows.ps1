# Venturi for Windows (x86_64) as a zip: vv-app.exe with FFmpeg's DLLs next to
# it, where Windows looks for them first. Needs Rust (MSVC), LLVM, and an
# FFmpeg 9 shared build in FFMPEG_DIR (.github/actions/ffmpeg-windows gets one).
#
# Usage: scripts\build-windows.ps1
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)

if (-not (Test-Path "$env:FFMPEG_DIR\bin\avcodec-*.dll")) {
    throw 'FFMPEG_DIR must point to an FFmpeg 9 shared build'
}
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$out = "$targetDir\windows"
$stage = "$out\Venturi"
$zip = "$out\Venturi-x86_64.zip"

cargo build -p vv-app --release
if ($LASTEXITCODE) { exit $LASTEXITCODE }

Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory $stage | Out-Null
Copy-Item "$targetDir\release\vv-app.exe" $stage
Copy-Item "$env:FFMPEG_DIR\bin\*.dll" $stage
Copy-Item LICENSE "$stage\LICENSE.txt"
Copy-Item "$env:FFMPEG_DIR\LICENSE.txt" "$stage\FFmpeg-LICENSE.txt"
Compress-Archive $stage $zip
Write-Host "Built $zip"
