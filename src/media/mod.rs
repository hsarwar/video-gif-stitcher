pub mod decoder;
pub mod exporter;
mod stamp;
pub mod thumbs;
mod turn;
pub mod video;

use std::path::{Path, PathBuf};

use ffmpeg::ffi;
use ffmpeg_the_third as ffmpeg;

#[derive(Debug, Clone)]
pub struct VideoMeta {
    pub path: PathBuf,
    pub file_name: String,
    pub duration: f64,
    pub start_time_sec: f64,
    /// Size of the upright picture, after any turn.
    pub width: u32,
    pub height: u32,
    pub turn: turn::Turn,
    pub fps: f64,
    pub codec_name: String,
    pub time_base: ffmpeg::Rational,
}

impl VideoMeta {
    pub fn display_meta(&self) -> String {
        let dur = crate::state::fmt_ruler(self.duration);
        let fps = if (self.fps - self.fps.round()).abs() < 0.05 {
            format!("{:.0}", self.fps)
        } else {
            format!("{:.2}", self.fps)
        };
        format!(
            "{dur} · {}×{} · {fps} fps · {}",
            self.width, self.height, self.codec_name
        )
    }
}

use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>, // tightly packed RGBA (Arc avoids memcpy when looping cached preview)
    pub pts_sec: f64,
    pub gif_time_sec: Option<f64>,
    pub clip_index: Option<usize>,
    pub seek_gen: u64,
}

/// Called by a worker thread whenever it has news, so the engine does not need
/// to know what is listening.
#[derive(Clone)]
pub struct Notify(std::sync::Arc<dyn Fn() + Send + Sync>);

impl Notify {
    pub fn new(f: impl Fn() + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(f))
    }

    pub fn call(&self) {
        (self.0)();
    }
}

pub fn is_eagain(err: &ffmpeg::Error) -> bool {
    // On Windows MSVC (and Linux), POSIX EAGAIN is 11.
    const EAGAIN: i32 = 11;
    matches!(err, ffmpeg::Error::Other { errno } if *errno == EAGAIN)
}

pub fn init_ffmpeg() -> Result<(), String> {
    ffmpeg::init().map_err(|e| format!("Failed to initialize FFmpeg: {e}"))?;
    // Suppress noisy ffmpeg stderr logs during normal scrubbing.
    ffmpeg::log::set_level(ffmpeg::log::Level::Error);
    Ok(())
}

/// Opens a video file, discards all non-video streams (audio/subs/data) for speed,
/// and returns `(input_ctx, video_stream_index, decoder, meta)`.
pub fn open_video_stream(
    path: &Path,
) -> Result<
    (
        ffmpeg::format::context::Input,
        usize,
        ffmpeg::decoder::Video,
        VideoMeta,
    ),
    String,
> {
    let mut ictx = ffmpeg::format::input(path)
        .map_err(|e| format!("Could not open '{}': {e}", path.display()))?;

    let video_stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| "No video stream found in file".to_string())?;
    let stream_index = video_stream.index();
    let time_base = video_stream.time_base();

    // Discard every non-video stream (no audio decoding / demuxing overhead).
    unsafe {
        let fmt_ptr = ictx.as_mut_ptr();
        let nb = (*fmt_ptr).nb_streams as usize;
        for i in 0..nb {
            if i != stream_index {
                let st = *(*fmt_ptr).streams.add(i);
                (*st).discard = ffi::AVDiscard::ALL;
            }
        }
    }

    let video_stream = ictx
        .stream(stream_index)
        .ok_or_else(|| "Video stream vanished".to_string())?;

    let turn = turn::Turn::of(&video_stream);
    let start_time_raw = video_stream.start_time();
    let start_time_sec = if start_time_raw != ffi::AV_NOPTS_VALUE {
        start_time_raw as f64 * f64::from(time_base)
    } else {
        0.0
    };

    let duration_sec = {
        let st_dur = video_stream.duration();
        if st_dur != ffi::AV_NOPTS_VALUE && st_dur > 0 {
            st_dur as f64 * f64::from(time_base)
        } else {
            let ctx_dur = ictx.duration();
            if ctx_dur != ffi::AV_NOPTS_VALUE && ctx_dur > 0 {
                ctx_dur as f64 / f64::from(ffi::AV_TIME_BASE)
            } else {
                0.0
            }
        }
    };

    let fps = {
        let avg = video_stream.avg_frame_rate();
        let r = video_stream.rate();
        let f = if avg.denominator() > 0 && avg.numerator() > 0 {
            f64::from(avg)
        } else if r.denominator() > 0 && r.numerator() > 0 {
            f64::from(r)
        } else {
            30.0
        };
        if f.is_finite() && f > 0.1 && f <= 240.0 {
            f
        } else {
            30.0
        }
    };

    let mut codec_ctx = ffmpeg::codec::context::Context::from_parameters(video_stream.parameters())
        .map_err(|e| format!("Failed to create codec context: {e}"))?;

    // Enable multi-threaded decoding (auto thread count).
    codec_ctx.set_threading(ffmpeg::codec::threading::Config {
        kind: ffmpeg::codec::threading::Type::Frame,
        count: 0,
    });

    let decoder = codec_ctx
        .decoder()
        .video()
        .map_err(|e| format!("Unsupported video codec: {e}"))?;

    let codec_name = decoder
        .codec()
        .map(|c| c.name().to_uppercase())
        .unwrap_or_else(|| "VIDEO".to_string());

    let (width, height) = turn.size((decoder.width(), decoder.height()));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let meta = VideoMeta {
        path: path.to_path_buf(),
        file_name,
        duration: duration_sec,
        start_time_sec,
        width,
        height,
        turn,
        fps,
        codec_name,
        time_base,
    };

    Ok((ictx, stream_index, decoder, meta))
}

/// Computes `(dst_w, dst_h)` scaled to fit within `max_w` while keeping even dimensions
/// and preserving aspect ratio (never upscaling).
pub fn fit_width(src_w: u32, src_h: u32, max_w: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (640, 360);
    }
    if src_w <= max_w {
        return ((src_w / 2 * 2).max(2), (src_h / 2 * 2).max(2));
    }
    let w = (max_w / 2 * 2).max(2);
    let h = (((w as f64) * (src_h as f64) / (src_w as f64)).round() as u32 / 2 * 2).max(2);
    (w, h)
}

/// Converts a decoded FFmpeg video frame into a tightly packed RGBA buffer.
pub fn copy_rgba_packed(frame: &ffmpeg::util::frame::Video) -> Vec<u8> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let stride = frame.stride(0);
    let src = frame.data(0);
    let row_bytes = w * 4;
    let mut out = vec![0u8; row_bytes * h];
    for y in 0..h {
        let s = y * stride;
        let d = y * row_bytes;
        out[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
    }
    out
}

/// Computes normalized frame PTS in seconds relative to `start_time_sec`.
pub fn frame_pts_sec(
    frame: &ffmpeg::util::frame::Video,
    time_base: ffmpeg::Rational,
    start_time_sec: f64,
) -> f64 {
    let raw = frame.timestamp().or_else(|| frame.pts()).unwrap_or(0);
    (raw as f64 * f64::from(time_base) - start_time_sec).max(0.0)
}

/// Performs a backward keyframe seek in the given video stream's time_base.
/// Uses `av_seek_frame` directly on `stream_index` with `AVSEEK_FLAG_BACKWARD`
/// (avoiding `avformat_seek_file(-1, ..ts)` which returns EPERM on many MP4/MKV files).
pub fn seek_backward(
    ictx: &mut ffmpeg::format::context::Input,
    stream_index: usize,
    meta: &VideoMeta,
    target_sec: f64,
) -> Result<(), String> {
    let clamped = target_sec.clamp(0.0, meta.duration.max(0.0));
    let abs_sec = meta.start_time_sec + clamped;
    let tb = f64::from(meta.time_base);
    let ts_stream = if tb > 0.0 && tb.is_finite() {
        (abs_sec / tb).round() as i64
    } else {
        (abs_sec * f64::from(ffi::AV_TIME_BASE)).round() as i64
    };
    let sidx = if tb > 0.0 && tb.is_finite() {
        stream_index as i32
    } else {
        -1
    };

    unsafe {
        let rc = ffi::av_seek_frame(
            ictx.as_mut_ptr(),
            sidx,
            ts_stream,
            ffi::AVSEEK_FLAG_BACKWARD,
        );
        if rc >= 0 {
            return Ok(());
        }
        // Fallback: looser range seek on the same stream.
        let rc2 = ffi::avformat_seek_file(
            ictx.as_mut_ptr(),
            sidx,
            i64::MIN,
            ts_stream,
            i64::MAX,
            ffi::AVSEEK_FLAG_BACKWARD,
        );
        if rc2 >= 0 {
            return Ok(());
        }
        // Final fallback: seek by AV_TIME_BASE on default stream.
        let ts_av = (abs_sec * f64::from(ffi::AV_TIME_BASE)).round() as i64;
        let rc3 = ffi::av_seek_frame(ictx.as_mut_ptr(), -1, ts_av, ffi::AVSEEK_FLAG_BACKWARD);
        if rc3 >= 0 {
            return Ok(());
        }
        Err(format!(
            "Seek to {clamped:.2}s failed: {}",
            ffmpeg::Error::from(rc)
        ))
    }
}
