# GIF Stitcher

Cut the best moments out of a video and turn them into a GIF. A small, fast Windows app with a command line and an MCP server for AI assistants. Everything runs on your computer.

**[Download for Windows](https://github.com/hsarwar/video-gif-stitcher/releases/latest/download/video-gif-stitcher-win64.zip)** (64-bit, 7 MB) · [All versions](https://github.com/hsarwar/video-gif-stitcher/releases)

![GIF Stitcher with nine clips marked on the timeline of a video](assets/screenshot.png)

## What it does

- Mark clips on a timeline with thumbnails, drag their edges to trim, and reorder them
- **Auto cut**: spread any number of equal clips evenly over the whole video
- **Contact sheets**: play the clips side by side in a grid, such as 3×3
- Show the original video time in a corner of the GIF
- Crop, change speed, choose the quality, or shrink the GIF to fit a file size
- Preview the finished GIF before saving it
- Save the same clips as an MP4 with sound, or as lossless MKV

## Run it

1. [Download the zip](https://github.com/hsarwar/video-gif-stitcher/releases/latest/download/video-gif-stitcher-win64.zip) and extract it into a folder.
2. Install FFmpeg, once. Right-click `setup.ps1` and choose **Run with PowerShell**. It downloads FFmpeg 8.1 (95 MB) and puts it beside the program.
3. Open `video-gif-stitcher.exe` and drop a video on the window.

The app is not signed, so Windows may show "Windows protected your PC" the first time. Choose **More info**, then **Run anyway**.

If Windows blocks the script, run it from a terminal in that folder:

```powershell
powershell -ExecutionPolicy Bypass -File .\setup.ps1
```

Or install FFmpeg yourself. It must be version 8, the **shared** build, in a folder on your PATH:

```powershell
winget install --id Gyan.FFmpeg.Shared --version 8.1
```

Mark the start of a clip with `I` and the end with `O`, or press **Auto cut**. Then choose **Create GIF**.

## Command line

The same program works without its window:

```powershell
# Nine evenly spaced clips in a 3x3 grid, with the time shown
video-gif-stitcher gif movie.mp4 --auto 9x1s --sheet 3x3 --stamp top-left

# Exact clips, one after another
video-gif-stitcher gif movie.mp4 --clip 1:20-1:22 --clip 5:03-5:04 -o cut.gif

# Ignore the credits, and fit in 5 MB
video-gif-stitcher gif movie.mp4 --auto 9x1s --skip-end 10:00 --max-size 5MB
```

| Command | Purpose |
|---|---|
| `info` | Show the length, size, frame rate and codec |
| `frame` | Save still pictures |
| `gif` | Make a GIF |
| `video` | Join clips into a new video |
| `mcp` | Run as an MCP server |

Add `--help` to a command to see its options. Existing files are only replaced with `--overwrite`.

## Use it from an AI assistant

`video-gif-stitcher mcp` is an [MCP](https://modelcontextprotocol.io) server with four tools: `video_info`, `view_frames`, `make_gif` and `make_video`.

For Claude Code:

```powershell
claude mcp add --scope user gif-stitcher -- C:\path\to\video-gif-stitcher.exe mcp
```

For other apps that support MCP servers:

```json
{
  "mcpServers": {
    "gif-stitcher": {
      "command": "C:\\path\\to\\video-gif-stitcher.exe",
      "args": ["mcp"]
    }
  }
}
```

Then ask for something like "make a GIF of movie.mp4 with 9 evenly spaced 1 second clips". The assistant receives pictures from the video only when it uses `view_frames`.

## Build it

You need Windows, [Rust](https://rustup.rs) with the Visual Studio C++ build tools, and [LLVM](https://github.com/llvm/llvm-project/releases) (for `libclang.dll`).

```powershell
.\scripts\setup.ps1   # Downloads FFmpeg 8.1 into .deps, once
.\scripts\build.ps1
```

The finished program and its FFmpeg files are placed in `dist`.

## License

[MIT](LICENSE). FFmpeg is separate and has its own license: the build that `setup.ps1` downloads is under GPLv3.
