//! Direct video export. Each input seek decodes through the cut instead of
//! copying from the previous keyframe. No GIF settings or preview pixels enter here.
use crate::state::ClipRange;
use ffmpeg_the_third as ffmpeg;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Mp4,
    Lossless,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Lossless => "mkv",
        }
    }
}

pub(super) fn executable() -> Result<PathBuf, String> {
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let beside = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(name);
    if beside.is_file() {
        return Ok(beside);
    }
    // FFmpeg may also be installed separately, in a folder on PATH.
    let path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(found) = std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
    {
        return Ok(found);
    }
    // Developers running cargo test or cargo run use the same FFmpeg kit.
    #[cfg(any(test, debug_assertions))]
    if let Some(root) = option_env!("FFMPEG_DIR") {
        let binary = Path::new(root).join("bin").join(name);
        if binary.is_file() {
            return Ok(binary);
        }
    }
    Err(format!(
        "Missing {name}. Install FFmpeg, or keep {name} beside GIF Stitcher."
    ))
}

fn command(
    source: &Path,
    clips: &[ClipRange],
    format: Format,
    keep_audio: bool,
) -> Result<Command, String> {
    if clips.is_empty() {
        return Err("Select at least one clip".into());
    }
    let input = ffmpeg::format::input(source).map_err(|e| e.to_string())?;
    let video = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or("No video track")?;
    let audio = input
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .filter(|_| keep_audio);
    let nominal = video.rate();
    let avg = video.avg_frame_rate();
    let cfr = nominal.numerator() > 0
        && nominal.denominator() > 0
        && avg.denominator() > 0
        && (f64::from(nominal) - f64::from(avg)).abs() < 0.001;
    let mut cmd = Command::new(executable()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    let mut filters = String::new();
    let mut inputs = String::new();
    for (i, clip) in clips.iter().enumerate() {
        if clip.start_us < 0 || clip.end_us <= clip.start_us {
            return Err("Invalid clip range".into());
        }
        let duration = format!("{:.6}", (clip.end_us - clip.start_us) as f64 / 1_000_000.0);
        cmd.args([
            "-threads",
            "2",
            "-ss",
            &format!("{:.6}", clip.start_us as f64 / 1_000_000.0),
            "-t",
            &duration,
            "-i",
        ])
        .arg(source);
        filters.push_str(&format!(
            "[{i}:{}]setpts=PTS-STARTPTS[v{i}];",
            video.index()
        ));
        inputs.push_str(&format!("[v{i}]"));
        if let Some(a) = &audio {
            filters.push_str(&format!("[{i}:{}]aresample=async=1:first_pts=0,apad=whole_dur={duration},atrim=duration={duration},asetpts=PTS-STARTPTS[a{i}];",a.index()));
            inputs.push_str(&format!("[a{i}]"));
        }
    }
    let has_audio = audio.is_some();
    filters.push_str(&format!(
        "{inputs}concat=n={}:v=1:a={}[v]",
        clips.len(),
        u8::from(has_audio)
    ));
    if has_audio {
        filters.push_str("[a]");
    }
    cmd.args(["-filter_complex", &filters, "-map", "[v]"]);
    if has_audio {
        cmd.args(["-map", "[a]"]);
    }
    // Preserve exact rational frame rates (including 30000/1001). For VFR,
    // pass through timestamps from the concatenation graph without resampling.
    if cfr {
        cmd.args([
            "-fps_mode:v",
            "cfr",
            "-r:v",
            &format!("{}/{}", nominal.numerator(), nominal.denominator()),
        ]);
    } else {
        cmd.args(["-fps_mode:v", "passthrough", "-enc_time_base:v", "filter"]);
    }
    match format {
        Format::Mp4 => {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                "15",
                "-movflags",
                "+faststart",
            ]);
            if has_audio {
                cmd.args(["-c:a", "aac", "-b:a", "256k"]);
            }
        }
        Format::Lossless => {
            cmd.args(["-c:v", "ffv1", "-level", "3"]);
            if has_audio {
                cmd.args(["-c:a", "flac"]);
            }
        }
    }
    Ok(cmd)
}

pub fn has_audio(source: &Path) -> Result<bool, String> {
    let input = ffmpeg::format::input(source).map_err(|e| e.to_string())?;
    Ok(input.streams().best(ffmpeg::media::Type::Audio).is_some())
}

pub struct Job {
    child: Child,
    log: std::fs::File,
    temp: Option<NamedTempFile>,
    pub output: PathBuf,
    replace: bool,
}

impl Job {
    pub fn start(
        source: &Path,
        clips: &[ClipRange],
        format: Format,
        keep_audio: bool,
        output: PathBuf,
        replace: bool,
    ) -> Result<Self, String> {
        if output
            .canonicalize()
            .ok()
            .is_some_and(|p| Some(p) == source.canonicalize().ok())
        {
            return Err("Choose a different filename to preserve the source video.".into());
        }
        let mut cmd = command(source, clips, format, keep_audio)?;
        let temp = tempfile::Builder::new()
            .prefix(".stitch-")
            .suffix(&format!(".{}", format.extension()))
            .tempfile_in(output.parent().ok_or("Choose a destination folder")?)
            .map_err(|e| e.to_string())?;
        let log = tempfile::tempfile().map_err(|e| e.to_string())?;
        let child = cmd
            .arg(temp.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log.try_clone().map_err(|e| e.to_string())?)
            .spawn()
            .map_err(|e| format!("Could not start FFmpeg. {e}"))?;
        Ok(Self {
            child,
            log,
            temp: Some(temp),
            output,
            replace,
        })
    }

    pub fn poll(&mut self) -> Result<bool, String> {
        let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        if !status.success() {
            let _ = self.log.rewind();
            let mut reason = String::new();
            let _ = (&mut self.log).take(1024).read_to_string(&mut reason);
            return Err(format!("Video encoding failed. {}", reason.trim()));
        }
        let temp = self.temp.take().ok_or("No pending video")?;
        let probe = ffmpeg::format::input(temp.path())
            .map_err(|e| format!("Could not verify video. {e}"))?;
        if probe.streams().best(ffmpeg::media::Type::Video).is_none() {
            return Err("No frames were produced for these cuts.".into());
        }
        drop(probe);
        if self.replace {
            temp.persist(&self.output)
        } else {
            temp.persist_noclobber(&self.output)
        }
        .map_err(|e| format!("Could not save video. {e}"))?;
        Ok(true)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "VGS_TEST_VIDEO is a 12s silent 30fps test pattern"]
    fn reordered_silent_video_and_cancel() {
        super::super::init_ffmpeg().unwrap();
        let src = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("result.mp4");
        let clips = cuts();
        let mut job = Job::start(&src, &clips, Format::Mp4, true, out.clone(), false).unwrap();
        wait(&mut job);
        let result = ffmpeg::format::input(&out).unwrap();
        assert!(result.streams().best(ffmpeg::media::Type::Audio).is_none());
        let v = result.streams().best(ffmpeg::media::Type::Video).unwrap();
        assert_eq!(v.frames(), 60);
        assert_eq!(f64::from(v.avg_frame_rate()), 30.0);
        drop(result);
        let previous = std::fs::read(&out).unwrap();
        drop(Job::start(&src, &clips, Format::Mp4, true, out.clone(), true).unwrap());
        assert_eq!(std::fs::read(&out).unwrap(), previous);
        assert!(Job::start(&src, &clips, Format::Mp4, true, src.clone(), true).is_err());
    }

    fn cuts() -> [ClipRange; 2] {
        [
            ClipRange {
                id: 2,
                start_us: 2_100_000,
                end_us: 3_100_000,
            },
            ClipRange {
                id: 1,
                start_us: 300_000,
                end_us: 1_300_000,
            },
        ]
    }

    fn wait(job: &mut Job) {
        let start = std::time::Instant::now();
        while !job.poll().unwrap() {
            assert!(start.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }

    #[test]
    #[ignore = "Set VGS_TEST_AV to a 4s 1280x720 30000/1001 fps test video with audio"]
    fn audio_and_fractional_rate() {
        super::super::init_ffmpeg().unwrap();
        let src = PathBuf::from(std::env::var_os("VGS_TEST_AV").unwrap());
        let dir = tempfile::tempdir().unwrap();
        for format in [Format::Mp4, Format::Lossless] {
            let out = dir
                .path()
                .join(format!("test clips.{}", format.extension()));
            let mut job = Job::start(&src, &cuts(), format, true, out.clone(), false).unwrap();
            wait(&mut job);
            let (input, _, _, meta) = super::super::open_video_stream(&out).unwrap();
            assert!(input.streams().best(ffmpeg::media::Type::Audio).is_some());
            println!(
                "{format:?} {}x{} at {} fps, {}s",
                meta.width, meta.height, meta.fps, meta.duration
            );
            assert_eq!((meta.width, meta.height), (1280, 720));
            assert!((meta.fps - 30000.0 / 1001.0).abs() < 0.001);
            assert!((meta.duration - 2.0).abs() < 0.04);
            if format == Format::Lossless {
                let hashes = |file: &Path| {
                    let output = Command::new(executable().unwrap())
                        .args(["-loglevel", "error", "-i"])
                        .arg(file)
                        .args([
                            "-map",
                            "0:v:0",
                            "-fps_mode",
                            "passthrough",
                            "-f",
                            "framemd5",
                            "-",
                        ])
                        .output()
                        .unwrap();
                    assert!(output.status.success());
                    String::from_utf8(output.stdout)
                        .unwrap()
                        .lines()
                        .filter(|l| !l.starts_with('#'))
                        .map(|l| l.split(',').next_back().unwrap().trim().to_string())
                        .collect::<Vec<_>>()
                };
                let source = hashes(&src);
                let frames = hashes(&out);
                assert_eq!(frames.len(), 60);
                assert_eq!(frames[..30], source[63..93]);
                assert_eq!(frames[30..], source[9..39]);
            }
        }
    }
}
