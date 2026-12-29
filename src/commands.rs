//! What GIF Stitcher can do without its window. The command line and the MCP
//! server both run these, and both describe them from the same table.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::media::{self, DecodedFrame, VideoMeta, decoder, exporter, video};
use crate::state::{
    ClipRange, Corner, Crop, ExportSettings, GIF_MAX_FPS, LoopMode, MAX_AUTO_CLIPS, MIN_CLIP,
    QualityPreset, Sheet, edit_time, parse_time_input, uniform_ranges,
};

pub struct Opt {
    pub name: &'static str,
    /// What the value looks like, or empty for an on/off switch.
    pub value: &'static str,
    pub repeats: bool,
    pub help: &'static str,
}

const fn opt(name: &'static str, value: &'static str, help: &'static str) -> Opt {
    Opt {
        name,
        value,
        repeats: false,
        help,
    }
}

const fn many(name: &'static str, value: &'static str, help: &'static str) -> Opt {
    Opt {
        name,
        value,
        repeats: true,
        help,
    }
}

pub struct Command {
    pub name: &'static str,
    pub help: &'static str,
    pub options: &'static [Opt],
}

const CLIP: Opt = many(
    "clip",
    "START-END",
    "A part of the video, such as 1:20-1:22.5. Clips play in the order given",
);
const AUTO: Opt = opt(
    "auto",
    "COUNTxLENGTH",
    "Evenly spread clips instead, such as 9x1s",
);
const RANGE: Opt = opt(
    "range",
    "START-END",
    "With auto or count: spread over this part only, such as 1:00-9:30",
);
const SKIP_END: Opt = opt(
    "skip-end",
    "TIME",
    "With auto or count: ignore this much at the end, such as 10:00 for credits",
);
const SKIP_CLIPS: Opt = opt(
    "skip-clips",
    "NUMBERS",
    "Leave out these clips, such as 7-9 or 2,5. The others stay the same",
);
const OUTPUT: Opt = opt(
    "output",
    "FILE",
    "Where to save. Default: beside the video, with _clips or _frame added to its name",
);
const OVERWRITE: Opt = opt("overwrite", "", "Replace the output file if it exists");

pub const INFO: Command = Command {
    name: "info",
    help: "Show a video's length, size, frame rate and codec",
    options: &[],
};
pub const FRAME: Command = Command {
    name: "frame",
    help: "Get still pictures from a video",
    options: &[
        many("at", "TIME", "Time of a frame, such as 1:20 or 80.5"),
        opt(
            "count",
            "N",
            "This many evenly spread frames instead of exact times",
        ),
        RANGE,
        SKIP_END,
        opt("width", "PIXELS", "Shrink to this width"),
        OUTPUT,
        OVERWRITE,
    ],
};
pub const GIF: Command = Command {
    name: "gif",
    help: "Make a GIF from parts of a video",
    options: &[
        CLIP,
        AUTO,
        RANGE,
        SKIP_END,
        SKIP_CLIPS,
        opt(
            "sheet",
            "COLSxROWS",
            "Play the clips side by side in a grid, such as 3x3, or auto",
        ),
        opt(
            "stamp",
            "CORNER",
            "Show the video time: top-left, top-right, bottom-left or bottom-right",
        ),
        opt("width", "PIXELS", "Width, or source. Default: 640"),
        opt("fps", "N", "Frames per second, 1 to 50. Default: 15"),
        opt("speed", "X", "Playback speed, 0.25 to 4. Default: 1"),
        opt(
            "quality",
            "LEVEL",
            "compact, balanced or high. Default: balanced",
        ),
        opt(
            "loop",
            "MODE",
            "forever, ping-pong or once. Default: forever",
        ),
        opt(
            "crop",
            "X,Y,W,H",
            "Use only this area, in pixels of the original video",
        ),
        opt(
            "max-size",
            "SIZE",
            "Shrink the GIF until it fits, such as 5MB or 800KB",
        ),
        OUTPUT,
        OVERWRITE,
    ],
};
pub const VIDEO: Command = Command {
    name: "video",
    help: "Join parts of a video into a new video at original size, with sound",
    options: &[
        CLIP,
        AUTO,
        RANGE,
        SKIP_END,
        SKIP_CLIPS,
        opt(
            "lossless",
            "",
            "Save exact pixels as MKV instead of high quality MP4",
        ),
        opt("no-audio", "", "Leave out the sound"),
        OUTPUT,
        OVERWRITE,
    ],
};

/// A video and the options chosen for one command.
#[derive(Debug)]
pub struct Args {
    video: PathBuf,
    options: Vec<(String, String)>,
}

impl Args {
    pub fn new(
        command: &Command,
        video: PathBuf,
        options: Vec<(String, String)>,
    ) -> Result<Self, String> {
        for (i, (name, _)) in options.iter().enumerate() {
            let known = command
                .options
                .iter()
                .find(|o| o.name == name)
                .ok_or_else(|| format!("Unknown option '{name}' for {}", command.name))?;
            if !known.repeats && options[..i].iter().any(|(n, _)| n == name) {
                return Err(format!("Use '{name}' only once"));
            }
        }
        if !video.is_file() {
            return Err(format!("No such file: {}", video.display()));
        }
        Ok(Self { video, options })
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        let found = self.options.iter().find(|(n, _)| n == name)?;
        Some(found.1.trim())
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.options
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, value)| value.trim())
    }

    fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    fn meta(&self) -> Result<VideoMeta, String> {
        Ok(media::open_video_stream(&self.video)?.3)
    }

    /// The chosen file, or one named after the video.
    fn output(&self, suffix: &str, extensions: &[&str]) -> Result<PathBuf, String> {
        let path = match self.get("output") {
            Some(path) => PathBuf::from(path),
            None => {
                let stem = self.video.file_stem().unwrap_or_default().to_string_lossy();
                self.video
                    .with_file_name(format!("{stem}_{suffix}.{}", extensions[0]))
            }
        };
        let fits = path
            .extension()
            .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)));
        if !fits {
            return Err(format!(
                "The output name must end in .{}",
                extensions.join(" or .")
            ));
        }
        std::path::absolute(path).map_err(|e| e.to_string())
    }

    /// Fail before any work is done if the result could not be saved.
    fn check_free(&self, path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        if path.canonicalize().ok() == self.video.canonicalize().ok() {
            return Err("Choose a different output to keep the source video.".into());
        }
        if !self.has("overwrite") {
            return Err(format!(
                "{} already exists. Choose another output or use overwrite.",
                path.display()
            ));
        }
        Ok(())
    }

    /// The part of the video that evenly spread clips or frames may use.
    fn window(&self, duration: f64) -> Result<(f64, f64), String> {
        match (self.get("range"), self.get("skip-end")) {
            (Some(_), Some(_)) => Err("Use either range or skip-end, not both".into()),
            (Some(range), None) => parse_range(range, duration),
            (None, Some(skip)) => {
                let end = duration - parse_time(skip, duration)?;
                if end < MIN_CLIP {
                    return Err("skip-end leaves nothing of the video".into());
                }
                Ok((0.0, end))
            }
            (None, None) => Ok((0.0, duration)),
        }
    }

    fn clips(&self, duration: f64) -> Result<Vec<ClipRange>, String> {
        let ranges: Vec<(f64, f64)> = match (self.get("auto"), self.has("clip")) {
            (Some(_), true) => return Err("Use either clip or auto, not both".into()),
            (None, false) => {
                return Err("Choose clips, such as clip 1:20-1:22 or auto 9x1s".into());
            }
            (Some(auto), false) => {
                let (count, length) = auto
                    .split_once(['x', 'X', '×'])
                    .and_then(|(n, len)| Some((n.trim().parse().ok()?, parse_time_input(len)?)))
                    .ok_or_else(|| format!("Expected something like 9x1s, not '{auto}'"))?;
                if count > MAX_AUTO_CLIPS {
                    return Err(format!("Use at most {MAX_AUTO_CLIPS} clips"));
                }
                let (from, to) = self.window(duration)?;
                uniform_ranges(to - from, length, count)?
                    .into_iter()
                    .map(|(start, end)| (from + start, from + end))
                    .collect()
            }
            (None, true) if self.has("range") || self.has("skip-end") => {
                return Err("Use range and skip-end with auto, not clip".into());
            }
            (None, true) => self
                .all("clip")
                .map(|text| parse_range(text, duration))
                .collect::<Result<_, _>>()?,
        };
        let skipped = match self.get("skip-clips") {
            Some(text) => parse_numbers(text, ranges.len())?,
            None => Vec::new(),
        };
        let kept: Vec<_> = ranges
            .into_iter()
            .zip(1..)
            .map(|((start, end), id)| ClipRange {
                id,
                start_us: (start * 1_000_000.0).round() as i64,
                end_us: (end * 1_000_000.0).round() as i64,
            })
            .filter(|clip| !skipped.contains(&clip.id))
            .collect();
        if kept.is_empty() {
            return Err("skip-clips leaves no clips".into());
        }
        Ok(kept)
    }

    fn gif_settings(&self, clips: usize) -> Result<ExportSettings, String> {
        let mut s = ExportSettings::default();
        if let Some(text) = self.get("sheet") {
            let sheet = if text.eq_ignore_ascii_case("auto") {
                Sheet::for_clips(clips)
            } else {
                let (cols, rows) = text
                    .split_once(['x', 'X', '×'])
                    .and_then(|(c, r)| Some((c.trim().parse().ok()?, r.trim().parse().ok()?)))
                    .ok_or_else(|| format!("Expected something like 3x3, not '{text}'"))?;
                Sheet { cols, rows }
            };
            let sides = 1..=Sheet::MAX_SIDE;
            if !sides.contains(&sheet.cols) || !sides.contains(&sheet.rows) {
                return Err(format!("A sheet has 1 to {} columns and rows", sides.end()));
            }
            if sheet.cells() < clips {
                return Err(format!(
                    "{clips} clips do not fit in a {}x{} sheet",
                    sheet.cols, sheet.rows
                ));
            }
            s.sheet = Some(sheet);
        }
        if let Some(text) = self.get("stamp") {
            s.stamp = Some(choose("stamp", text, &Corner::ALL, Corner::label)?);
        }
        if let Some(text) = self.get("quality") {
            use QualityPreset::*;
            let all = [Compact, Balanced, High];
            s.quality = choose("quality", text, &all, QualityPreset::label)?;
        }
        if let Some(text) = self.get("loop") {
            use LoopMode::*;
            s.loop_mode = choose("loop", text, &[Forever, PingPong, Once], LoopMode::label)?;
        }
        if let Some(text) = self.get("width") {
            s.width = if text.eq_ignore_ascii_case("source") {
                0
            } else {
                number("width", text, 16.0, 16_384.0)? as u32
            };
        }
        if let Some(text) = self.get("fps") {
            s.fps = number("fps", text, 1.0, GIF_MAX_FPS as f64)? as u32;
        }
        if let Some(text) = self.get("speed") {
            let text = text.trim_end_matches(['x', 'X', '×']);
            s.speed_pct = (number("speed", text, 0.25, 4.0)? * 100.0).round() as u32;
        }
        if let Some(text) = self.get("max-size") {
            s.target_kb = parse_size(text)?;
        }
        if let Some(text) = self.get("crop") {
            let values: Vec<u32> = text
                .split(',')
                .filter_map(|v| v.trim().parse().ok())
                .collect();
            let [x, y, w, h] = values[..] else {
                return Err(format!("Expected crop as X,Y,W,H, not '{text}'"));
            };
            s.crop = Some(Crop { x, y, w, h });
        }
        Ok(s)
    }
}

fn choose<T: Copy>(
    name: &str,
    text: &str,
    all: &[T],
    label: fn(T) -> &'static str,
) -> Result<T, String> {
    let key = |item: &T| label(*item).to_lowercase().replace(' ', "-");
    all.iter()
        .find(|item| key(item).eq_ignore_ascii_case(text))
        .copied()
        .ok_or_else(|| {
            let names: Vec<_> = all.iter().map(key).collect();
            format!("'{text}' is not a {name}. Use {}", names.join(", "))
        })
}

fn number(name: &str, text: &str, min: f64, max: f64) -> Result<f64, String> {
    text.trim()
        .parse()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("{name} must be a number from {min} to {max}, not '{text}'"))
}

/// Decimal kilobytes, from text such as 5MB.
fn parse_size(text: &str) -> Result<u32, String> {
    let lower = text.to_lowercase();
    let (digits, scale) = if let Some(n) = lower.strip_suffix("mb") {
        (n, 1000.0)
    } else if let Some(n) = lower.strip_suffix("kb") {
        (n, 1.0)
    } else {
        return Err(format!("Expected a size such as 5MB, not '{text}'"));
    };
    let kb: f64 = digits.trim().parse().map_err(|_| "Invalid size")?;
    if !(1.0..=4_000_000.0).contains(&(kb * scale)) {
        return Err(format!("'{text}' is not a usable size"));
    }
    Ok((kb * scale) as u32)
}

/// Clip numbers, from text such as 2,5 or 7-9.
fn parse_numbers(text: &str, count: usize) -> Result<Vec<u64>, String> {
    let mut numbers = Vec::new();
    for part in text.split(',') {
        let (first, last) = part.split_once(['-', '–']).unwrap_or((part, part));
        let (first, last): (u64, u64) = first
            .trim()
            .parse()
            .ok()
            .zip(last.trim().parse().ok())
            .ok_or_else(|| format!("Expected clip numbers such as 7-9 or 2,5, not '{text}'"))?;
        if first < 1 || first > last || last > count as u64 {
            return Err(format!("'{part}' is not among clips 1 to {count}"));
        }
        numbers.extend(first..=last);
    }
    Ok(numbers)
}

fn parse_time(text: &str, duration: f64) -> Result<f64, String> {
    let time = parse_time_input(text)
        .filter(|t| *t >= 0.0)
        .ok_or_else(|| format!("'{text}' is not a time. Use seconds (80.5) or 1:20.5"))?;
    // Printed times are rounded, so the exact end may read as slightly later.
    if time > duration + 0.001 {
        return Err(format!(
            "{} is past the end of the video ({})",
            timecode(time),
            timecode(duration)
        ));
    }
    Ok(time.min(duration))
}

fn parse_range(text: &str, duration: f64) -> Result<(f64, f64), String> {
    let (start, end) = text
        .split_once(['-', '–'])
        .ok_or_else(|| format!("Expected START-END such as 1:20-1:22, not '{text}'"))?;
    let (start, end) = (parse_time(start, duration)?, parse_time(end, duration)?);
    if end - start < MIN_CLIP - 1e-6 {
        return Err(format!("'{text}' must be at least {MIN_CLIP}s long"));
    }
    Ok((start, end))
}

/// Exact to the millisecond, in a form every time option accepts.
pub fn timecode(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{ms:03}")
    } else {
        format!("{m}:{s:02}.{ms:03}")
    }
}

pub fn info(args: &Args) -> Result<String, String> {
    let meta = args.meta()?;
    let bytes = std::fs::metadata(&args.video).map_or(0, |m| m.len());
    let sound = if video::has_audio(&args.video)? {
        "yes"
    } else {
        "no"
    };
    Ok(format!(
        "{}\nLength: {}\nSize: {}×{}\nFrame rate: {} fps\nCodec: {}\nSound: {sound}\nFile size: {}",
        meta.file_name,
        timecode(meta.duration),
        meta.width,
        meta.height,
        (meta.fps * 1000.0).round() / 1000.0,
        meta.codec_name,
        file_size(bytes),
    ))
}

/// Hands over each requested frame in turn, so only one is held in memory.
pub fn frames(
    args: &Args,
    most: usize,
    cancel: &AtomicBool,
    mut each: impl FnMut(DecodedFrame) -> Result<(), String>,
) -> Result<(), String> {
    let duration = args.meta()?.duration;
    let times = match (args.get("count"), args.has("at")) {
        (Some(_), true) => return Err("Use either at or count, not both".into()),
        (None, false) => return Err("Choose frames, such as at 1:20 or count 9".into()),
        (Some(count), false) => {
            let count = number("count", count, 1.0, most as f64)? as u32;
            let (start, end) = args.window(duration)?;
            let share = (end - start) / count as f64;
            (0..count)
                .map(|i| start + (i as f64 + 0.5) * share)
                .collect()
        }
        (None, true) if args.has("range") || args.has("skip-end") => {
            return Err("Use range and skip-end with count, not at".into());
        }
        (None, true) => args
            .all("at")
            .map(|t| parse_time(t, duration))
            .collect::<Result<Vec<_>, _>>()?,
    };
    if times.len() > most {
        return Err(format!("Ask for at most {most} frames at once"));
    }
    let width = match args.get("width") {
        Some(text) => number("width", text, 16.0, 16_384.0)? as u32,
        None => u32::MAX,
    };
    decoder::frames_at(&args.video, &times, width, |frame| {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        each(frame)
    })
}

pub fn encode(frame: DecodedFrame, format: image::ImageFormat) -> Result<Vec<u8>, String> {
    let pixels = std::sync::Arc::unwrap_or_clone(frame.pixels);
    let picture = image::RgbaImage::from_raw(frame.width, frame.height, pixels)
        .map(image::DynamicImage::from)
        .ok_or("Incomplete frame")?
        .to_rgb8();
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, format)
        .map_err(|e| format!("Could not encode the picture: {e}"))?;
    Ok(bytes.into_inner())
}

pub fn save_frames(args: &Args, cancel: &AtomicBool) -> Result<String, String> {
    let output = args.output("frame", &["png", "jpg", "jpeg"])?;
    let png = output
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let format = if png {
        image::ImageFormat::Png
    } else {
        image::ImageFormat::Jpeg
    };
    // Several frames are numbered: shot_1.png, shot_2.png...
    let single = !args.has("count") && args.all("at").count() == 1;
    let name = |n: usize| {
        if single {
            return output.clone();
        }
        let stem = output.file_stem().unwrap_or_default().to_string_lossy();
        let ext = output.extension().unwrap_or_default().to_string_lossy();
        output.with_file_name(format!("{stem}_{n}.{ext}"))
    };
    let mut saved = Vec::new();
    frames(args, 100, cancel, |frame| {
        let path = name(saved.len() + 1);
        args.check_free(&path)?;
        let time = timecode(frame.pts_sec);
        let bytes = encode(frame, format)?;
        let dir = path.parent().ok_or("Choose an output folder")?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        persist(file.into_temp_path(), &path, args.has("overwrite"))?;
        saved.push(format!("{time}  {}", path.display()));
        Ok(())
    })?;
    Ok(saved.join("\n"))
}

fn persist(file: tempfile::TempPath, path: &Path, overwrite: bool) -> Result<(), String> {
    if overwrite {
        file.persist(path)
    } else {
        file.persist_noclobber(path)
    }
    .map_err(|e| format!("Could not save {}: {e}", path.display()))
}

const CANCELLED: &str = "Cancelled. Nothing was saved.";

pub fn gif(
    args: &Args,
    cancel: &AtomicBool,
    progress: exporter::Progress,
) -> Result<String, String> {
    let meta = args.meta()?;
    let output = args.output("clips", &["gif"])?;
    args.check_free(&output)?;
    let clips = args.clips(meta.duration)?;
    let settings = args.gif_settings(clips.len())?;
    let file = tempfile::Builder::new()
        .prefix(".stitch-")
        .suffix(".gif")
        .tempfile_in(output.parent().ok_or("Choose an output folder")?)
        .map_err(|e| format!("Could not write to the output folder: {e}"))?
        .into_temp_path();
    let (bytes, frames, actual) = exporter::run_export(
        args.video.clone(),
        file.to_path_buf(),
        clips.clone(),
        settings,
        cancel,
        progress,
    )?
    .ok_or(CANCELLED)?;
    persist(file, &output, args.has("overwrite"))?;
    let (w, h) = actual.resolved_dims(meta.width, meta.height);
    Ok(format!(
        "Saved {}\n{w}×{h}, {} fps, {frames} frames, {}\n{}",
        output.display(),
        actual.fps,
        file_size(bytes),
        list_clips(&clips)
    ))
}

pub fn video(args: &Args, cancel: &AtomicBool) -> Result<String, String> {
    let meta = args.meta()?;
    let format = if args.has("lossless") {
        video::Format::Lossless
    } else {
        video::Format::Mp4
    };
    let output = args.output("clips", &[format.extension()])?;
    args.check_free(&output)?;
    let clips = args.clips(meta.duration)?;
    let mut job = video::Job::start(
        &args.video,
        &clips,
        format,
        !args.has("no-audio"),
        output.clone(),
        args.has("overwrite"),
    )?;
    while !job.poll()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into()); // Dropping the job stops FFmpeg.
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let bytes = std::fs::metadata(&output).map_or(0, |m| m.len());
    Ok(format!(
        "Saved {}\n{}×{}, {}\n{}",
        output.display(),
        meta.width,
        meta.height,
        file_size(bytes),
        list_clips(&clips)
    ))
}

fn list_clips(clips: &[ClipRange]) -> String {
    let seconds = |us: i64| us as f64 / 1_000_000.0;
    let total: i64 = clips.iter().map(|c| c.end_us - c.start_us).sum();
    let ranges: Vec<_> = clips
        .iter()
        .map(|c| {
            let (start, end) = (seconds(c.start_us), seconds(c.end_us));
            // Keep the original numbers, so skip-clips can refer to them.
            format!("{}) {}-{}", c.id, timecode(start), timecode(end))
        })
        .collect();
    format!(
        "Clips ({} of source): {}",
        edit_time(seconds(total)),
        ranges.join(", ")
    )
}

fn file_size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.2} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.0} KB", (bytes as f64 / 1e3).ceil())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(options: &[(&str, &str)]) -> Args {
        Args {
            video: "movie.mp4".into(),
            options: options
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn times_and_ranges_round_trip() {
        assert_eq!(timecode(80.5), "1:20.500");
        assert_eq!(timecode(3723.25), "1:02:03.250");
        assert_eq!(parse_time(&timecode(3723.25), 4000.0), Ok(3723.25));
        assert_eq!(parse_range("1:20-1:22.5", 100.0), Ok((80.0, 82.5)));
        // The printed length may round up past the true end.
        assert_eq!(parse_time("10.000", 9.9996), Ok(9.9996));
        for bad in ["5", "5-5.1", "8-6", "-3-4", "1-200", "a-b"] {
            assert!(parse_range(bad, 100.0).is_err(), "{bad}");
        }
    }

    #[test]
    fn clips_and_settings_follow_the_options() {
        let auto = args(&[("auto", "4x1s")]).clips(12.0).unwrap();
        assert_eq!(auto.len(), 4);
        assert_eq!((auto[0].start_us, auto[0].end_us), (1_000_000, 2_000_000));
        assert!(args(&[]).clips(12.0).is_err());
        assert!(
            args(&[("auto", "4x1s"), ("clip", "1-2")])
                .clips(12.0)
                .is_err()
        );
        assert!(args(&[("auto", "20x1s")]).clips(12.0).is_err());
        assert!(args(&[("auto", "101x0.2")]).clips(900.0).is_err());

        let starts = |options: &[(&str, &str)]| {
            let clips = args(options).clips(12.0)?;
            Ok::<_, String>(clips.iter().map(|c| c.start_us / 1000).collect::<Vec<_>>())
        };
        let auto = ("auto", "4x1s");
        assert_eq!(
            starts(&[auto, ("range", "4-12")]).unwrap(),
            [4500, 6500, 8500, 10500]
        );
        assert_eq!(
            starts(&[auto, ("skip-end", "4")]).unwrap(),
            [500, 2500, 4500, 6500]
        );
        assert_eq!(
            starts(&[auto, ("skip-clips", "3-4")]).unwrap(),
            [1000, 4000]
        );
        assert_eq!(
            starts(&[auto, ("skip-clips", "1, 3")]).unwrap(),
            [4000, 10000]
        );
        assert_eq!(
            starts(&[("clip", "1-2"), ("clip", "5-6"), ("skip-clips", "1")]).unwrap(),
            [5000]
        );
        for bad in [
            [auto, ("skip-clips", "1-4")],
            [auto, ("skip-clips", "5")],
            [auto, ("skip-clips", "0")],
            [auto, ("skip-clips", "last")],
            [auto, ("skip-end", "12")],
            [auto, ("skip-end", "9")],
            [("clip", "1-2"), ("skip-end", "4")],
            [("clip", "1-2"), ("range", "0-4")],
        ] {
            assert!(starts(&bad).is_err(), "{bad:?}");
        }

        let s = args(&[
            ("sheet", "auto"),
            ("stamp", "Bottom-Right"),
            ("width", "source"),
            ("speed", "1.5x"),
            ("loop", "ping-pong"),
            ("quality", "high"),
            ("max-size", "2.5MB"),
            ("crop", "10, 20, 300, 200"),
        ])
        .gif_settings(9)
        .unwrap();
        assert_eq!(s.sheet, Some(Sheet { cols: 3, rows: 3 }));
        assert_eq!(s.stamp, Some(Corner::BottomRight));
        assert_eq!((s.width, s.speed_pct, s.target_kb), (0, 150, 2500));
        assert_eq!(s.loop_mode, LoopMode::PingPong);
        assert_eq!(s.quality, QualityPreset::High);
        assert_eq!(
            s.crop.map(|c| (c.x, c.y, c.w, c.h)),
            Some((10, 20, 300, 200))
        );
        for bad in [
            ("sheet", "2x2"),
            ("sheet", "0x9"),
            ("fps", "51"),
            ("fps", "nan"),
            ("speed", "9"),
            ("stamp", "middle"),
            ("max-size", "5"),
            ("crop", "1,2,3"),
        ] {
            assert!(args(&[bad]).gif_settings(9).is_err(), "{bad:?}");
        }
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn files_are_saved_and_never_replaced_by_accident() {
        media::init_ffmpeg().unwrap();
        let source = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let go = AtomicBool::new(false);
        let with = |command: &Command, name: &str, options: &[(&str, &str)]| {
            let mut options = args(options).options;
            let path = dir.path().join(name).display().to_string();
            options.push(("output".into(), path));
            Args::new(command, source.clone(), options).unwrap()
        };
        let small = [("clip", "1-1.5"), ("clip", "6-6.5"), ("width", "160")];
        let make = with(&GIF, "a.gif", &small);
        let text = gif(&make, &go, &|_, _| {}).unwrap();
        assert!(text.contains("160×90, 15 fps, 15 frames"), "{text}");
        let first = std::fs::read(dir.path().join("a.gif")).unwrap();
        assert!(first.starts_with(b"GIF89a"));
        assert!(
            gif(&make, &go, &|_, _| {})
                .unwrap_err()
                .contains("already exists")
        );

        // Cancelling an overwrite keeps the old file and leaves nothing behind.
        let mut again = small.to_vec();
        again.push(("overwrite", "true"));
        let again = with(&GIF, "a.gif", &again);
        let stop = AtomicBool::new(true);
        assert!(gif(&again, &stop, &|_, _| {}).is_err());
        assert_eq!(std::fs::read(dir.path().join("a.gif")).unwrap(), first);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        gif(&again, &go, &|_, _| {}).unwrap();

        let shots = with(&FRAME, "s.png", &[("count", "3"), ("width", "160")]);
        let text = save_frames(&shots, &go).unwrap();
        assert_eq!(text.lines().count(), 3);
        let picture = image::open(dir.path().join("s_3.png")).unwrap();
        assert_eq!((picture.width(), picture.height()), (160, 90));
        assert!(text.starts_with("0:02.000"), "{text}");

        video(&with(&VIDEO, "v.mp4", &small[..2]), &go).unwrap();
        let joined = media::open_video_stream(&dir.path().join("v.mp4"))
            .unwrap()
            .3;
        assert!((joined.duration - 1.0).abs() < 0.05);

        // The source is safe even when asked to overwrite it.
        let copy = dir.path().join("source.gif");
        std::fs::copy(dir.path().join("a.gif"), &copy).unwrap();
        let options = args(&[
            ("clip", "0-0.5"),
            ("overwrite", "true"),
            ("output", copy.to_str().unwrap()),
        ]);
        let own = Args::new(&GIF, copy.clone(), options.options).unwrap();
        assert!(gif(&own, &go, &|_, _| {}).unwrap_err().contains("source"));
    }
}
