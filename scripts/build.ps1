param(
    [ValidateSet("debug", "release")]
    [string]$Profile = "release",
    [string]$FfmpegDir = (Join-Path $PSScriptRoot "..\.deps\ffmpeg-8.1-full_build-shared"),
    [string]$LibClangPath = "C:\Program Files\LLVM\bin"
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$FfmpegDir = (Resolve-Path $FfmpegDir).Path

if (-not (Test-Path (Join-Path $LibClangPath "libclang.dll"))) {
    throw "libclang.dll not found in $LibClangPath"
}
if (-not (Test-Path (Join-Path $FfmpegDir "include\libavcodec\avcodec.h"))) {
    throw "FFmpeg dev headers not found in $FfmpegDir"
}

$env:FFMPEG_DIR = $FfmpegDir
$env:LIBCLANG_PATH = $LibClangPath

Push-Location $repoRoot
try {
    $argsList = @("build")
    if ($Profile -eq "release") {
        $argsList += "--release"
    }
    cargo @argsList
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }

    $outDir = Join-Path $repoRoot "target\$Profile"
    Copy-Item -Path (Join-Path $FfmpegDir "bin\*.dll"), (Join-Path $FfmpegDir "bin\ffmpeg.exe") -Destination $outDir -Force
    Write-Host "Copied FFmpeg runtime DLLs to $outDir"

    if ($Profile -eq "release") {
        $distDir = Join-Path $repoRoot "dist"
        New-Item -ItemType Directory -Force -Path $distDir | Out-Null
        Copy-Item -Path (Join-Path $outDir "video-gif-stitcher.exe") -Destination $distDir -Force
        Copy-Item -Path (Join-Path $FfmpegDir "bin\*.dll"), (Join-Path $FfmpegDir "bin\ffmpeg.exe") -Destination $distDir -Force
        Write-Host "Portable bundle ready in $distDir"
    }
}
finally {
    Pop-Location
}
