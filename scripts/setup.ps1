<#
.SYNOPSIS
Downloads the exact FFmpeg version GIF Stitcher needs.

.DESCRIPTION
Beside video-gif-stitcher.exe, or with -AppFolder, puts the FFmpeg files next
to the program. In the source code's scripts folder, prepares .deps for building.
#>
param(
    [string]$AppFolder,
    [string]$DepsFolder = (Join-Path $PSScriptRoot "..\.deps")
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue" # The progress bar makes downloads far slower.

$name = "ffmpeg-8.1-full_build-shared"
$url = "https://github.com/GyanD/codexffmpeg/releases/download/8.1/$name.zip"
$sha256 = "E184E012CA9A3527ED45D61F8E250C50B07B8661D90849820EA754239049EFB4"

if (-not $AppFolder -and (Test-Path (Join-Path $PSScriptRoot "video-gif-stitcher.exe"))) {
    $AppFolder = $PSScriptRoot
    $pause = $true # Started by hand, so keep the window open to show the result.
}
if ($AppFolder) {
    if (-not (Test-Path (Join-Path $AppFolder "video-gif-stitcher.exe"))) {
        throw "video-gif-stitcher.exe is not in $AppFolder"
    }
}
elseif (Test-Path (Join-Path $DepsFolder $name)) {
    Write-Host "FFmpeg is already in $(Join-Path $DepsFolder $name)"
    return
}

$work = Join-Path ([IO.Path]::GetTempPath()) "gif-stitcher-$([Guid]::NewGuid())"
New-Item -ItemType Directory -Path $work | Out-Null
try {
    $zip = Join-Path $work "ffmpeg.zip"
    Write-Host "Downloading FFmpeg 8.1 (95 MB)..."
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing

    if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $sha256) {
        throw "The download does not match the expected file, so it was not used. Try again."
    }
    Write-Host "Extracting..."
    Expand-Archive -Path $zip -DestinationPath $work
    $source = Join-Path $work $name

    if ($AppFolder) {
        Copy-Item (Join-Path $source "bin\*.dll"), (Join-Path $source "bin\ffmpeg.exe") $AppFolder -Force
        Copy-Item (Join-Path $source "LICENSE") (Join-Path $AppFolder "FFmpeg-LICENSE.txt") -Force
        Write-Host "Ready. Open video-gif-stitcher.exe in $AppFolder"
    }
    else {
        New-Item -ItemType Directory -Force -Path $DepsFolder | Out-Null
        # Copy, because the temporary folder can be on another drive.
        Copy-Item $source $DepsFolder -Recurse
        Write-Host "Ready. Run scripts\build.ps1 next."
    }
}
catch {
    if (-not $pause) { throw }
    Write-Host "FFmpeg was not installed. $_" -ForegroundColor Red
    $failed = $true
}
finally {
    Remove-Item $work -Recurse -Force
}
if ($pause) { Read-Host "Press Enter to close" | Out-Null }
if ($failed) { exit 1 }
