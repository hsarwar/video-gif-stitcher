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

# Robocopy skips unchanged files, which a running copy of the program may have locked.
function Copy-Ffmpeg([string]$Destination) {
    robocopy (Join-Path $FfmpegDir "bin") $Destination *.dll ffmpeg.exe /R:1 /W:1 | Out-Null
    if ($LASTEXITCODE -ge 8) {
        throw "Could not copy the FFmpeg files to $Destination"
    }
}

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
    Copy-Ffmpeg $outDir
    Write-Host "Copied FFmpeg runtime DLLs to $outDir"

    if ($Profile -eq "release") {
        $distDir = Join-Path $repoRoot "dist"
        New-Item -ItemType Directory -Force -Path $distDir | Out-Null
        Copy-Item -Path (Join-Path $outDir "video-gif-stitcher.exe") -Destination $distDir -Force
        Copy-Ffmpeg $distDir
        Write-Host "Ready to run in $distDir"

        # Everything needed to run, with FFmpeg's own files unchanged.
        $zip = Join-Path $outDir "video-gif-stitcher-win64.zip"
        Copy-Item (Join-Path $FfmpegDir "LICENSE") (Join-Path $outDir "FFmpeg-LICENSE.txt") -Force
        Copy-Item (Join-Path $repoRoot "LICENSE") (Join-Path $outDir "LICENSE.txt") -Force
        $names = @("video-gif-stitcher.exe", "ffmpeg.exe", "LICENSE.txt", "FFmpeg-LICENSE.txt")
        $names += Get-ChildItem (Join-Path $FfmpegDir "bin\*.dll") | ForEach-Object Name
        Compress-Archive -Force -DestinationPath $zip -Path ($names | ForEach-Object { Join-Path $outDir $_ })
        Write-Host "Download for others: $zip"
    }
}
finally {
    Pop-Location
}
exit 0
