<#
.SYNOPSIS
Downloads the FFmpeg 8.1 files needed to build and test GIF Stitcher.

.DESCRIPTION
Only for building from source. Finished downloads of GIF Stitcher include these files.
#>
param([string]$DepsFolder = (Join-Path $PSScriptRoot "..\.deps"))

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue" # The progress bar makes downloads far slower.

$name = "ffmpeg-8.1-full_build-shared"
$url = "https://github.com/GyanD/codexffmpeg/releases/download/8.1/$name.zip"
$sha256 = "E184E012CA9A3527ED45D61F8E250C50B07B8661D90849820EA754239049EFB4"

if (Test-Path (Join-Path $DepsFolder $name)) {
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
    New-Item -ItemType Directory -Force -Path $DepsFolder | Out-Null
    # Copy, because the temporary folder can be on another drive.
    Copy-Item (Join-Path $work $name) $DepsFolder -Recurse
    Write-Host "Ready. Run scripts\build.ps1 next."
}
finally {
    Remove-Item $work -Recurse -Force
}
