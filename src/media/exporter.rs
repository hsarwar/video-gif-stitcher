use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags as SwsFlags};
use ffmpeg::util::frame::video::Video as VideoFrame;
use ffmpeg::{Dictionary, Packet, Rational, codec, filter, format};
use ffmpeg_the_third as ffmpeg;

use crate::media::{Notify, frame_pts_sec, is_eagain, open_video_stream, seek_backward, stamp};
use crate::state::{ClipRange, Crop, ExportSettings, LoopMode, QualityPreset, Sheet};

/// Every cell of a sheet is held in memory, since all clips play at once.
const SHEET_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const SHEET_BACKGROUND: [u8; 4] = [12, 12, 14, 255];

/// The temporary GIF stays alive until both the player and its reader close.
#[derive(Debug, Clone)]
pub struct Draft {
    pub file: Arc<tempfile::TempPath>,
    pub bytes: u64,
    pub frames: u64,
    pub actual: ExportSettings,
}

impl Draft {
    /// Save the exact bytes reviewed by the user, even across drives.
    pub fn save(&self, path: &std::path::Path, overwrite: bool) -> std::io::Result<()> {
        let mut src = std::fs::File::open(&*self.file)?;
        let mut tmp =
            tempfile::NamedTempFile::new_in(path.parent().unwrap_or(std::path::Path::new(".")))?;
        let copied = std::io::copy(&mut src, &mut tmp)?;
        if copied != self.bytes {
            return Err(std::io::Error::other(
                "Incomplete GIF. Try creating it again.",
            ));
        }
        tmp.as_file().sync_all()?;
        if overwrite {
            tmp.persist(path)?;
        } else {
            tmp.persist_noclobber(path)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum ExportEvent {
    Progress { fraction: f32, status: String },
    Done(Draft),
    Cancelled,
    Error(String),
}

pub struct ExportJob {
    pub rx: Receiver<ExportEvent>,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ExportJob {
    pub fn start(
        source_path: PathBuf,
        clips: Vec<ClipRange>,
        settings: ExportSettings,
        notify: Notify,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel);

        let handle = thread::Builder::new()
            .name("gif-exporter".into())
            .spawn(move || {
                let render = || -> Result<ExportEvent, String> {
                    let file = tempfile::Builder::new()
                        .prefix("gif-stitcher-")
                        .suffix(".gif")
                        .tempfile()
                        .map_err(|e| format!("Cannot prepare GIF preview: {e}"))?
                        .into_temp_path();
                    match run_export(
                        source_path,
                        file.to_path_buf(),
                        clips,
                        settings,
                        &cancel_clone,
                        &|fraction, status| {
                            let _ = tx.send(ExportEvent::Progress { fraction, status });
                            notify.call();
                        },
                    )? {
                        Some((bytes, frames, actual)) => Ok(ExportEvent::Done(Draft {
                            file: Arc::new(file),
                            bytes,
                            frames,
                            actual,
                        })),
                        None => Ok(ExportEvent::Cancelled),
                    }
                };
                let _ = tx.send(render().unwrap_or_else(ExportEvent::Error));
                notify.call();
            })
            .expect("failed to spawn export thread");

        Self {
            rx,
            cancel,
            worker: Some(handle),
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn drain(&self) -> Vec<ExportEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.rx.try_recv() {
            out.push(evt);
        }
        out
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Told how far an export is, from 0 to 1, and what it is doing.
pub type Progress<'a> = &'a dyn Fn(f32, String);

/// Crop in packed RGBA so odd offsets and dimensions are exact even for
/// subsampled YUV inputs. Both export passes use this same path.
#[derive(Default)]
struct Cropper {
    converter: Option<SwsContext>,
    rgba: Option<VideoFrame>,
    region: Option<VideoFrame>,
}

impl Cropper {
    fn extract(&mut self, frame: &VideoFrame, crop: Crop) -> Result<&VideoFrame, String> {
        let (w, h) = (frame.width(), frame.height());
        if !crop.valid(w, h) {
            return Err("Crop is outside the source frame".into());
        }
        if self.converter.as_ref().is_none_or(|s| {
            let input = s.input();
            (input.width, input.height, input.format) != (w, h, frame.format())
        }) {
            self.converter = Some(
                SwsContext::get(
                    frame.format(),
                    w,
                    h,
                    format::Pixel::RGBA,
                    w,
                    h,
                    SwsFlags::BILINEAR,
                )
                .map_err(|e| format!("Crop conversion failed: {e}"))?,
            );
            self.rgba = Some(VideoFrame::empty());
        }
        let rgba = self.rgba.as_mut().unwrap();
        self.converter
            .as_mut()
            .unwrap()
            .run(frame, rgba)
            .map_err(|e| format!("Crop conversion failed: {e}"))?;
        if self
            .region
            .as_ref()
            .is_none_or(|r| (r.width(), r.height()) != (crop.w, crop.h))
        {
            self.region = Some(VideoFrame::new(format::Pixel::RGBA, crop.w, crop.h));
        }
        let region = self.region.as_mut().unwrap();
        let src_stride = rgba.stride(0);
        let dst_stride = region.stride(0);
        let bytes = crop.w as usize * 4;
        let src = rgba.data(0);
        let dst = region.data_mut(0);
        for y in 0..crop.h as usize {
            let start = (y + crop.y as usize) * src_stride + crop.x as usize * 4;
            let out = y * dst_stride;
            dst[out..out + bytes].copy_from_slice(&src[start..start + bytes]);
        }
        Ok(region)
    }
}

/// Decodes and yields scaled `RGBA` frames at `fps` across all `clips` in exact order.
fn stream_clip_frames(
    source_path: &PathBuf,
    clips: &[ClipRange],
    dst_w: u32,
    dst_h: u32,
    settings: ExportSettings,
    cancel: &AtomicBool,
    mut on_frame: impl FnMut(VideoFrame, u64) -> Result<(), String>,
) -> Result<bool, String> {
    let (mut ictx, stream_index, mut decoder, meta) = open_video_stream(source_path)?;
    // Crop and scale in the stored direction, then turn the smaller picture.
    let crop = settings
        .crop
        .map(|c| meta.turn.source_area(c, (meta.width, meta.height)));
    let (dst_w, dst_h) = meta.turn.size((dst_w, dst_h));
    let mut scaler: Option<SwsContext> = None;
    let mut scaler_cfg = (format::Pixel::None, 0u32, 0u32);
    let rate = settings.sampling();
    let step = rate.step();
    let mut cropper = Cropper::default();
    let mut decoded = VideoFrame::empty();
    let mut emitted = 0u64;

    for (clip, slots) in clips.iter().zip(rate.counts(clips.iter().copied())) {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let start = (clip.start_us as f64 / 1_000_000.0).clamp(0.0, meta.duration.max(0.0));
        let end = (clip.end_us as f64 / 1_000_000.0).clamp(start, meta.duration.max(0.0));
        if end - start < 0.05 {
            continue;
        }

        seek_backward(&mut ictx, stream_index, &meta, start)?;
        decoder.flush();
        let mut eof_reached = false;
        let mut slot = 0;
        let mut next_sample = start;
        let mut last_scaled: Option<VideoFrame> = None;

        'clip: loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }

            let got = loop {
                match decoder.receive_frame(&mut decoded) {
                    Ok(()) => break true,
                    Err(ref e) if is_eagain(e) => {}
                    Err(ffmpeg::Error::Eof) => break false,
                    Err(e) => return Err(format!("Decode error during export: {e}")),
                }
                if eof_reached {
                    let _ = decoder.send_eof();
                    match decoder.receive_frame(&mut decoded) {
                        Ok(()) => break true,
                        Err(ffmpeg::Error::Eof) => break false,
                        Err(ref e) if is_eagain(e) => {
                            break false;
                        }
                        Err(e) => return Err(format!("Flush error during export: {e}")),
                    }
                }
                let mut sent = false;
                for (stream, pkt) in ictx.packets().flatten() {
                    if stream.index() == stream_index {
                        match decoder.send_packet(&pkt) {
                            Ok(()) => {
                                sent = true;
                                break;
                            }
                            Err(ref e) if is_eagain(e) => {
                                sent = true;
                                break;
                            }
                            Err(e) => return Err(format!("Packet error during export: {e}")),
                        }
                    }
                }
                if !sent {
                    eof_reached = true;
                    let _ = decoder.send_eof();
                }
            };

            if !got {
                break 'clip;
            }

            let pts = frame_pts_sec(&decoded, meta.time_base, meta.start_time_sec);
            if pts < start - (1.0 / meta.fps.max(1.0)) * 0.5 {
                continue;
            }

            // Convert current decoded frame to target RGBA only when needed.
            if pts >= end - 1e-7 && last_scaled.is_some() {
                break 'clip;
            }
            if pts + 0.5 / meta.fps.max(1.0) >= next_sample || pts + 1.0 / meta.fps.max(1.0) >= end
            {
                let decoded = match crop {
                    Some(crop) => cropper.extract(&decoded, crop)?,
                    None => &decoded,
                };
                let src_fmt = decoded.format();
                let src_w = decoded.width();
                let src_h = decoded.height();
                let cfg = (src_fmt, src_w, src_h);
                if scaler.is_none() || scaler_cfg != cfg {
                    let sws = SwsContext::get(
                        src_fmt,
                        src_w,
                        src_h,
                        format::Pixel::RGBA,
                        dst_w,
                        dst_h,
                        SwsFlags::LANCZOS,
                    )
                    .map_err(|e| format!("Failed to create Lanczos scaler: {e}"))?;
                    scaler = Some(sws);
                    scaler_cfg = cfg;
                }

                let mut scaled = VideoFrame::empty();
                scaler
                    .as_mut()
                    .unwrap()
                    .run(decoded, &mut scaled)
                    .map_err(|e| format!("Export scale error: {e}"))?;
                let mut scaled = meta.turn.upright(scaled);
                if let Some(corner) = settings.stamp {
                    stamp::draw(&mut scaled, pts.clamp(start, end), corner);
                }

                // Fill any missed sample slots cleanly for VFR / low-fps sources.
                while slot < slots && next_sample <= pts + 0.5 / meta.fps.max(1.0) {
                    on_frame(clone_frame_ref(&scaled)?, emitted)?;
                    emitted += 1;
                    slot += 1;
                    next_sample = start + slot as f64 * step;
                }
                last_scaled = Some(scaled);
            }

            if slot == slots || pts >= end {
                break 'clip;
            }
        }

        // Hold the last in-range frame when sampling faster than the source.
        while slot < slots {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let last = last_scaled
                .as_ref()
                .ok_or("No frame available for this clip")?;
            on_frame(clone_frame_ref(last)?, emitted)?;
            emitted += 1;
            slot += 1;
        }
    }

    Ok(true)
}

/// All frames of every sheet cell, scaled to the cell size.
struct SheetCells {
    sheet: Sheet,
    gap: u32,
    cell: (u32, u32),
    clips: Vec<Vec<VideoFrame>>,
}

impl SheetCells {
    fn decode(
        source_path: &PathBuf,
        clips: &[ClipRange],
        sheet: Sheet,
        area: Crop,
        settings: ExportSettings,
        cancel: &AtomicBool,
        mut on_clip: impl FnMut(usize),
    ) -> Result<Option<Self>, String> {
        let width = settings.sheet_width(area);
        let cell = sheet.cell_dims(width, area);
        let mut cells = Vec::with_capacity(clips.len());
        for (i, clip) in clips.iter().enumerate() {
            on_clip(i);
            let mut frames = Vec::new();
            let one = std::slice::from_ref(clip);
            let push = |frame, _| {
                frames.push(frame);
                Ok(())
            };
            if !stream_clip_frames(source_path, one, cell.0, cell.1, settings, cancel, push)? {
                return Ok(None);
            }
            cells.push(frames);
        }
        Ok(Some(Self {
            sheet,
            gap: sheet.gap(width),
            cell,
            clips: cells,
        }))
    }

    /// Shorter clips repeat until the longest one ends.
    fn compose(&self, index: u64, (w, h): (u32, u32)) -> VideoFrame {
        let mut out = VideoFrame::new(format::Pixel::RGBA, w, h);
        let stride = out.stride(0);
        let data = out.data_mut(0);
        for px in data.chunks_exact_mut(4) {
            px.copy_from_slice(&SHEET_BACKGROUND);
        }
        let (cw, ch) = self.cell;
        for (i, frames) in self.clips.iter().enumerate() {
            if frames.is_empty() {
                continue;
            }
            let frame = &frames[(index % frames.len() as u64) as usize];
            let x = (i as u32 % self.sheet.cols * (cw + self.gap)) as usize * 4;
            let y = (i as u32 / self.sheet.cols * (ch + self.gap)) as usize;
            let row = cw as usize * 4;
            for line in 0..ch as usize {
                let from = line * frame.stride(0);
                let to = (y + line) * stride + x;
                data[to..to + row].copy_from_slice(&frame.data(0)[from..from + row]);
            }
        }
        out
    }
}

fn clone_frame_ref(src: &VideoFrame) -> Result<VideoFrame, String> {
    let mut dst = VideoFrame::empty();
    unsafe {
        let rc = ffmpeg::ffi::av_frame_ref(dst.as_mut_ptr(), src.as_ptr());
        if rc < 0 {
            return Err("Failed to ref video frame".to_string());
        }
    }
    Ok(dst)
}

fn build_palette_graph(
    w: u32,
    h: u32,
    fps: u32,
    settings: ExportSettings,
) -> Result<filter::Graph, String> {
    let mut graph = filter::Graph::new();
    let args = format!(
        "video_size={w}x{h}:pix_fmt={}:time_base=1/{fps}:pixel_aspect=1/1",
        format::Pixel::RGBA.descriptor().unwrap().name()
    );
    let _ = graph
        .add(
            &filter::find("buffer").ok_or("Missing FFmpeg 'buffer' filter")?,
            "in",
            &args,
        )
        .map_err(|e| format!("Failed to add buffer source: {e}"))?;
    let _ = graph
        .add(
            &filter::find("buffersink").ok_or("Missing FFmpeg 'buffersink' filter")?,
            "out",
            "",
        )
        .map_err(|e| format!("Failed to add buffer sink: {e}"))?;

    let spec = format!(
        "palettegen=max_colors={}:stats_mode={}",
        settings.quality.max_colors(),
        settings.quality.stats_mode()
    );
    graph
        .output("in", 0)
        .map_err(|e| format!("Graph output error: {e}"))?
        .input("out", 0)
        .map_err(|e| format!("Graph input error: {e}"))?
        .parse(&spec)
        .map_err(|e| format!("Failed to parse palettegen graph: {e}"))?;
    graph
        .validate()
        .map_err(|e| format!("Invalid palettegen graph: {e}"))?;
    Ok(graph)
}

fn build_paletteuse_graph(
    w: u32,
    h: u32,
    fps: u32,
    settings: ExportSettings,
) -> Result<filter::Graph, String> {
    let mut graph = filter::Graph::new();
    let rgba_name = format::Pixel::RGBA.descriptor().unwrap().name();
    let v_args =
        format!("video_size={w}x{h}:pix_fmt={rgba_name}:time_base=1/{fps}:pixel_aspect=1/1");
    let p_args = format!("video_size=16x16:pix_fmt={rgba_name}:time_base=1/1:pixel_aspect=1/1");

    let _ = graph
        .add(
            &filter::find("buffer").ok_or("Missing FFmpeg 'buffer' filter")?,
            "video",
            &v_args,
        )
        .map_err(|e| format!("Failed to add video buffer: {e}"))?;
    let _ = graph
        .add(
            &filter::find("buffer").ok_or("Missing FFmpeg 'buffer' filter")?,
            "palette",
            &p_args,
        )
        .map_err(|e| format!("Failed to add palette buffer: {e}"))?;
    let _ = graph
        .add(
            &filter::find("buffersink").ok_or("Missing FFmpeg 'buffersink' filter")?,
            "out",
            "",
        )
        .map_err(|e| format!("Failed to add buffer sink: {e}"))?;

    let spec = format!(
        "[video][palette]paletteuse={}[out]",
        settings.quality.dither_args()
    );
    graph
        .output("video", 0)
        .map_err(|e| format!("Graph video link error: {e}"))?
        .output("palette", 0)
        .map_err(|e| format!("Graph palette link error: {e}"))?
        .input("out", 0)
        .map_err(|e| format!("Graph sink link error: {e}"))?
        .parse(&spec)
        .map_err(|e| format!("Failed to parse paletteuse graph: {e}"))?;
    graph
        .validate()
        .map_err(|e| format!("Invalid paletteuse graph: {e}"))?;
    Ok(graph)
}

/// Render the clips to `output_path`, replacing it only once the GIF is complete.
/// Returns its bytes, frames and final settings, or `None` when cancelled.
pub fn run_export(
    source_path: PathBuf,
    output_path: PathBuf,
    mut clips: Vec<ClipRange>,
    settings: ExportSettings,
    cancel: &AtomicBool,
    progress: Progress,
) -> Result<Option<(u64, u64, ExportSettings)>, String> {
    if clips.is_empty() {
        return Err("No clips selected for export".into());
    }
    let (_, _, _, meta) = open_video_stream(&source_path)?;
    if settings
        .crop
        .is_some_and(|c| !c.valid(meta.width, meta.height))
    {
        return Err("Invalid crop for this video".into());
    }
    if let Some(sheet) = settings.sheet {
        if sheet.cols == 0 || sheet.rows == 0 {
            return Err("The contact sheet needs at least one row and column".into());
        }
        clips.truncate(sheet.cells());
        let area = settings.area(meta.width, meta.height);
        let (w, h) = sheet.cell_dims(settings.sheet_width(area), area);
        let rate = settings.sampling();
        let frames: u64 = clips.iter().flat_map(|&c| rate.counts([c])).sum();
        if frames * w as u64 * h as u64 * 4 > SHEET_MAX_BYTES {
            return Err(
                "This contact sheet is too large. Use shorter clips, a smaller width or a lower frame rate."
                    .into(),
            );
        }
    }
    let limit = settings.target_kb as u64 * 1000;
    let mut actual = settings;
    actual.fps = settings.sampling().fps;
    let temp = TempGif::new(&output_path)?;
    for attempt in 1..=9 {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let (w, h) = actual.resolved_dims(meta.width, meta.height);
        let Some(frames) = encode_attempt(
            &source_path,
            &temp.0,
            &clips,
            actual,
            settings.area(meta.width, meta.height),
            (w, h),
            cancel,
            progress,
            attempt,
        )?
        else {
            return Ok(None);
        };
        let bytes = std::fs::metadata(&temp.0).map_err(|e| e.to_string())?.len();
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if limit == 0 || bytes <= limit {
            // Only replace the destination once the complete file meets the cap.
            std::fs::rename(&temp.0, &output_path)
                .map_err(|e| format!("Failed to save '{}': {e}", output_path.display()))?;
            progress(1.0, "Export complete!".into());
            return Ok(Some((bytes, frames, actual)));
        }
        let next = smaller_settings(actual, w, limit as f64 / bytes as f64);
        if next == actual {
            break;
        }
        actual = next;
    }
    Err("Could not meet this size. Increase the target or shorten the sequence. No file was replaced.".into())
}

/// Keep motion for near misses. Distribute larger reductions across
/// dimensions, palette quality and frame rate based on measured bytes.
fn smaller_settings(mut s: ExportSettings, width: u32, ratio: f64) -> ExportSettings {
    let mut remaining = ratio * 0.94;
    if ratio < 0.82 {
        let old = s.quality;
        s.quality = match old {
            QualityPreset::High if ratio > 0.45 => QualityPreset::Balanced,
            _ => QualityPreset::Compact,
        };
        remaining *= old.size_factor() / s.quality.size_factor();
    }
    if remaining < 0.78 || width <= 64 {
        let old = s.fps;
        s.fps = ((old as f64 * remaining.min(0.92).powf(0.32)) as u32).max(1);
        remaining *= old as f64 / s.fps as f64;
    }
    s.width = ((width as f64 * remaining.sqrt().clamp(0.35, 0.97)) as u32).max(2);
    s
}

struct TempGif(PathBuf);
impl TempGif {
    fn new(destination: &std::path::Path) -> Result<Self, String> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            destination.with_file_name(format!(".stitch-{}-{stamp}.gif", std::process::id()));
        std::fs::File::create_new(&path)
            .map_err(|e| format!("Cannot create temporary GIF: {e}"))?;
        Ok(Self(path))
    }
}
impl Drop for TempGif {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Supplies every output frame in order. False means the export was cancelled.
type Feed<'a> =
    &'a dyn Fn(&mut dyn FnMut(VideoFrame, u64) -> Result<(), String>) -> Result<bool, String>;

fn encode_attempt(
    source_path: &PathBuf,
    tmp_path: &PathBuf,
    clips: &[ClipRange],
    settings: ExportSettings,
    area: Crop,
    (dst_w, dst_h): (u32, u32),
    cancel: &AtomicBool,
    progress: Progress,
    attempt: u32,
) -> Result<Option<u64>, String> {
    let fps = settings.sampling().fps;
    let forward_frames = settings.forward_frames(clips);
    let total_frames = settings.loop_mode.output_frames(forward_frames);
    let prefix = if attempt > 1 {
        format!(
            "Retry {} · {dst_w}×{dst_h} · {fps} fps · {}  |  ",
            attempt - 1,
            settings.quality.label()
        )
    } else {
        String::new()
    };
    let report = |fraction: f32, status: String| progress(fraction, format!("{prefix}{status}"));

    let cells = match settings.sheet {
        Some(sheet) => {
            let decoded =
                SheetCells::decode(source_path, clips, sheet, area, settings, cancel, |i| {
                    report(0.02, format!("Reading clip {} / {}...", i + 1, clips.len()));
                })?;
            let Some(cells) = decoded else {
                return Ok(None);
            };
            Some(cells)
        }
        None => None,
    };
    // Both passes must see identical frames.
    let feed = |on_frame: &mut dyn FnMut(VideoFrame, u64) -> Result<(), String>| {
        let Some(cells) = &cells else {
            return stream_clip_frames(
                source_path,
                clips,
                dst_w,
                dst_h,
                settings,
                cancel,
                on_frame,
            );
        };
        for i in 0..forward_frames {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            on_frame(cells.compose(i, (dst_w, dst_h)), i)?;
        }
        Ok(true)
    };

    let graph = build_palette_graph(dst_w, dst_h, fps, settings)?;
    let Some(palette) = make_palette(graph, &feed, forward_frames, &report)? else {
        return Ok(None);
    };

    report(0.46, "Pass 2/2: Opening GIF encoder...".into());
    let mut writer = GifWriter::open(tmp_path, (dst_w, dst_h), settings, &palette, total_frames)?;
    let mut encode = |frame| {
        writer.push(frame)?;
        if writer.frames % 4 == 0 {
            let done = (writer.frames as f32 / total_frames as f32).min(1.0);
            report(
                0.46 + 0.50 * done,
                format!(
                    "Pass 2/2: Encoding GIF ({} / ~{total_frames} frames)...",
                    writer.frames
                ),
            );
        }
        Ok::<_, String>(())
    };
    let keep_reverse = settings.loop_mode == LoopMode::PingPong;
    let mut reverse_cache: Vec<VideoFrame> = Vec::new();
    let complete = feed(&mut |frame, _| {
        if keep_reverse {
            reverse_cache.push(clone_frame_ref(&frame)?);
        }
        encode(frame)
    })?;
    if !complete {
        return Ok(None);
    }
    // Reverse leg for seamless Ping-Pong loop (skip duplicate endpoints).
    if reverse_cache.len() > 2 {
        for frame in reverse_cache.into_iter().skip(1).rev().skip(1) {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            encode(frame)?;
        }
    }
    writer.finish().map(Some)
}

/// Pass 1: one palette for the whole GIF, streamed so memory stays constant.
fn make_palette(
    mut graph: filter::Graph,
    feed: Feed,
    total: u64,
    report: Progress,
) -> Result<Option<VideoFrame>, String> {
    report(
        0.02,
        "Pass 1/2: Analyzing frames & building GIF palette...".into(),
    );
    let complete = feed(&mut |mut frame, idx| {
        frame.set_pts(Some(idx as i64));
        graph
            .get("in")
            .ok_or("Missing palette input")?
            .source()
            .add(&frame)
            .map_err(|e| format!("Palette feed error: {e}"))?;
        let count = idx + 1;
        if idx % 5 == 0 {
            report(
                0.02 + 0.42 * (count as f32 / total as f32).min(1.0),
                format!("Pass 1/2: Building palette ({count} / ~{total} frames)..."),
            );
        }
        Ok(())
    })?;
    if !complete {
        return Ok(None);
    }
    graph
        .get("in")
        .ok_or("Missing palette input")?
        .source()
        .flush()
        .map_err(|e| format!("Palette flush error: {e}"))?;
    let mut palette = VideoFrame::empty();
    graph
        .get("out")
        .ok_or("Missing palette output")?
        .sink()
        .frame(&mut palette)
        .map_err(|e| format!("Failed to extract generated palette: {e}"))?;
    palette.set_pts(Some(0));
    Ok(Some(palette))
}

/// Pass 2: maps frames onto the palette and writes them to a GIF file.
struct GifWriter {
    graph: filter::Graph,
    encoder: ffmpeg::encoder::Video,
    output: format::context::Output,
    stream_index: usize,
    encoder_tb: Rational,
    stream_tb: Rational,
    frames: u64,
}

impl GifWriter {
    fn open(
        path: &PathBuf,
        (width, height): (u32, u32),
        settings: ExportSettings,
        palette: &VideoFrame,
        total_frames: u64,
    ) -> Result<Self, String> {
        let fps = settings.sampling().fps;
        let mut graph = build_paletteuse_graph(width, height, fps, settings)?;
        graph
            .get("palette")
            .ok_or("Missing palette buffer")?
            .source()
            .add(palette)
            .map_err(|e| format!("Failed to load palette into filtergraph: {e}"))?;
        graph
            .get("palette")
            .ok_or("Missing palette buffer")?
            .source()
            .flush()
            .map_err(|e| format!("Failed to finalize palette buffer: {e}"))?;

        let gif_codec =
            ffmpeg::encoder::find(codec::Id::GIF).ok_or("FFmpeg GIF encoder not available")?;
        let mut output = format::output(path)
            .map_err(|e| format!("Could not create temp output '{}': {e}", path.display()))?;
        let encoder_tb = Rational::new(1, fps as i32);
        let frame_rate = Rational::new(fps as i32, 1);
        let mut context = codec::context::Context::new_with_codec(gif_codec)
            .encoder()
            .video()
            .map_err(|e| format!("Failed to create GIF video encoder: {e}"))?;
        context.set_width(width);
        context.set_height(height);
        context.set_format(format::Pixel::PAL8);
        context.set_time_base(encoder_tb);
        context.set_frame_rate(Some(frame_rate));
        let encoder = context
            .open()
            .map_err(|e| format!("Failed to open GIF encoder: {e}"))?;

        let mut stream = output
            .add_stream(gif_codec)
            .map_err(|e| format!("Failed to add GIF output stream: {e}"))?;
        stream.set_time_base(encoder_tb);
        stream.set_avg_frame_rate(frame_rate);
        unsafe {
            let rc = ffmpeg::ffi::avcodec_parameters_from_context(
                (*stream.as_mut_ptr()).codecpar,
                encoder.as_ptr(),
            );
            if rc < 0 {
                return Err("Failed to copy GIF encoder parameters to output stream".into());
            }
        }
        let stream_index = stream.index();

        // FFmpeg GIF muxer: loop=0 means infinite loop, loop=-1 means play once.
        let mut options = Dictionary::new();
        match settings.loop_mode {
            LoopMode::Forever | LoopMode::PingPong => options.set("loop", "0"),
            LoopMode::Once => options.set("loop", "-1"),
        }
        // GIF stores delays in centiseconds. Supply the last delay explicitly,
        // including single-frame clips, for which there is no previous delay.
        let ticks = |n: u64| (n * 100 + fps as u64 / 2) / fps as u64;
        let final_delay = ticks(total_frames) - ticks(total_frames - 1);
        options.set("final_delay", &final_delay.to_string());
        output
            .write_header_with(options)
            .map_err(|e| format!("Failed to write GIF header: {e}"))?;
        let stream_tb = output
            .stream(stream_index)
            .ok_or("Missing GIF stream")?
            .time_base();
        Ok(Self {
            graph,
            encoder,
            output,
            stream_index,
            encoder_tb,
            stream_tb,
            frames: 0,
        })
    }

    fn push(&mut self, mut frame: VideoFrame) -> Result<(), String> {
        frame.set_pts(Some(self.frames as i64));
        self.graph
            .get("video")
            .ok_or("Missing video buffer")?
            .source()
            .add(&frame)
            .map_err(|e| format!("paletteuse input error: {e}"))?;
        self.encode_ready_frames()
    }

    fn encode_ready_frames(&mut self) -> Result<(), String> {
        let mut pal8 = VideoFrame::empty();
        while self
            .graph
            .get("out")
            .ok_or("Missing filter output")?
            .sink()
            .frame(&mut pal8)
            .is_ok()
        {
            pal8.set_pts(Some(self.frames as i64));
            self.encoder
                .send_frame(&pal8)
                .map_err(|e| format!("GIF encode frame error: {e}"))?;
            self.write_packets()?;
            self.frames += 1;
        }
        Ok(())
    }

    fn write_packets(&mut self) -> Result<(), String> {
        let mut packet = Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            packet.set_stream(self.stream_index);
            packet.rescale_ts(self.encoder_tb, self.stream_tb);
            packet
                .write_interleaved(&mut self.output)
                .map_err(|e| format!("Failed writing GIF packet: {e}"))?;
        }
        Ok(())
    }

    /// Flush everything still buffered. Returns the number of frames written.
    fn finish(mut self) -> Result<u64, String> {
        if let Some(mut video) = self.graph.get("video") {
            let _ = video.source().flush();
        }
        self.encode_ready_frames()?;
        self.encoder
            .send_eof()
            .map_err(|e| format!("GIF encoder EOF error: {e}"))?;
        self.write_packets()?;
        self.output
            .write_trailer()
            .map_err(|e| format!("Failed to write GIF trailer: {e}"))?;
        Ok(self.frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export_to(
        path: &PathBuf,
        out: &PathBuf,
        clips: &[ClipRange],
        settings: ExportSettings,
        cancel: &AtomicBool,
    ) -> (u64, u64) {
        let (path, out) = (path.clone(), out.clone());
        let done = run_export(path, out, clips.to_vec(), settings, cancel, &|_, _| {});
        let (bytes, frames, _) = done.unwrap().expect("not cancelled");
        (bytes, frames)
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn preset_budget_is_checked_against_file_bytes() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let clips = vec![ClipRange {
            id: 1,
            start_us: 0,
            end_us: 6_000_000,
        }];
        let settings = ExportSettings {
            fps: 30,
            width: 640,
            target_kb: 1000,
            ..Default::default()
        };
        let out = std::env::temp_dir().join(format!("vgs-budget-{}.gif", std::process::id()));
        let (bytes, frames, actual) = run_export(
            path,
            out.clone(),
            clips,
            settings,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .unwrap()
        .unwrap();
        assert!(bytes <= 1_000_000);
        assert_eq!(bytes, std::fs::metadata(&out).unwrap().len());
        assert_eq!(frames, actual.fps as u64 * 6);
        println!(
            "1 MB preset: {bytes} bytes, {} px @ {} fps, {} frames",
            actual.width, actual.fps, frames
        );
        std::fs::remove_file(out).unwrap();
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn cropped_speed_and_verified_limit() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let clips = vec![
            ClipRange {
                id: 1,
                start_us: 0,
                end_us: 1_000_000,
            },
            ClipRange {
                id: 2,
                start_us: 4_000_000,
                end_us: 5_000_000,
            },
        ];
        let out = std::env::temp_dir().join(format!("vgs-combined-{}.gif", std::process::id()));
        let mut s = ExportSettings {
            width: 0,
            fps: 20,
            speed_pct: 200,
            crop: Some(Crop {
                x: 39,
                y: 17,
                w: 357,
                h: 267,
            }),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let export = |s| {
            run_export(
                path.clone(),
                out.clone(),
                clips.clone(),
                s,
                &cancel,
                &|_, _| {},
            )
        };
        let (bytes, frames, actual) = export(s).unwrap().unwrap();
        assert_eq!(actual, s);
        assert_eq!(frames, 20);
        let data = std::fs::read(&out).unwrap();
        assert_eq!(&data[6..8], &357u16.to_le_bytes());
        assert_eq!(&data[8..10], &267u16.to_le_bytes());
        s.target_kb = (bytes / 3000).max(1) as u32;
        let (small, count, fitted) = export(s).unwrap().unwrap();
        assert!(small <= s.target_kb as u64 * 1000 && fitted.width < 357);
        assert_eq!(fitted.crop, s.crop);
        assert_eq!(count, fitted.fps as u64);
        println!(
            "Combined export: {bytes} → {small} bytes, {} KB cap, {} px @ {} fps",
            s.target_kb, fitted.width, fitted.fps
        );
        s.speed_pct = 25;
        s.width = 100;
        s.target_kb = 0;
        let (_, count, _) = export(s).unwrap().unwrap();
        assert_eq!(count, 160);
        let previous = std::fs::read(&out).unwrap();
        cancel.store(true, Ordering::SeqCst);
        assert!(export(s).unwrap().is_none());
        assert_eq!(std::fs::read(&out).unwrap(), previous);
        cancel.store(false, Ordering::SeqCst);
        s.target_kb = 1;
        if export(s).is_err() {
            assert_eq!(std::fs::read(&out).unwrap(), previous);
        } else {
            assert!(std::fs::metadata(&out).unwrap().len() <= 1000);
        }
        std::fs::remove_file(out).unwrap();
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn contact_sheet_plays_clips_together() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        // Seven clips in a 3x3 grid. The last is shorter and must repeat.
        let clips: Vec<_> = (0..7)
            .map(|i| ClipRange {
                id: i,
                start_us: i as i64 * 1_500_000,
                end_us: i as i64 * 1_500_000 + if i == 6 { 200_000 } else { 500_000 },
            })
            .collect();
        let settings = ExportSettings {
            width: 720,
            fps: 15,
            stamp: Some(crate::state::Corner::BottomRight),
            sheet: Some(Sheet { cols: 3, rows: 3 }),
            ..Default::default()
        };
        let out = std::env::var_os("VGS_SHEET_OUT").map_or_else(
            || std::env::temp_dir().join(format!("vgs-sheet-{}.gif", std::process::id())),
            PathBuf::from,
        );
        let cancel = AtomicBool::new(false);
        let export = |s| export_to(&path, &out, &clips, s, &cancel);
        // 0.5s at 15 fps rounds to 8 frames for every cell.
        assert_eq!(export(settings).1, 8);
        let (w, h) = settings.resolved_dims(640, 360);
        let frames: Vec<_> = image::AnimationDecoder::into_frames(
            image::codecs::gif::GifDecoder::new(std::io::BufReader::new(
                std::fs::File::open(&out).unwrap(),
            ))
            .unwrap(),
        )
        .map(|f| f.unwrap().into_buffer())
        .collect();
        assert_eq!(frames.len(), 8);
        assert_eq!(frames[0].dimensions(), (w, h));
        let (cw, ch) = settings.sheet.unwrap().cell_dims(720, Crop::full(640, 360));
        let gap = 3;
        let cell = |f: usize, i: u32| {
            image::imageops::crop_imm(&frames[f], i % 3 * (cw + gap), i / 3 * (ch + gap), cw, ch)
                .to_image()
        };
        for i in 0..7 {
            assert_ne!(cell(0, i), cell(2, i), "cell {i} does not move");
        }
        for i in 7..9 {
            assert!(
                cell(0, i)
                    .pixels()
                    .all(|p| p.0[..3].iter().all(|&v| v < 40))
            );
        }
        // 0.2s is three frames, so the short cell starts over at frame 3.
        let near = |a: &image::RgbaImage, b: &image::RgbaImage| {
            let sum: u64 = a
                .iter()
                .zip(b.iter())
                .map(|(a, b)| a.abs_diff(*b) as u64)
                .sum();
            sum as f64 / a.len() as f64
        };
        assert!(near(&cell(0, 6), &cell(3, 6)) < near(&cell(0, 6), &cell(1, 6)));
        // Works with a size limit and the ping-pong return leg.
        let limited = ExportSettings {
            target_kb: 150,
            loop_mode: LoopMode::PingPong,
            ..settings
        };
        assert!(export(limited).0 <= 150_000);
        if std::env::var_os("VGS_SHEET_OUT").is_some() {
            export(settings);
        } else {
            std::fs::remove_file(out).unwrap();
        }
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn timestamp_on_a_normal_sequence() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let clips = vec![ClipRange {
            id: 1,
            start_us: 2_000_000,
            end_us: 2_500_000,
        }];
        let dir = tempfile::tempdir().unwrap();
        let first = |stamp| {
            let out = dir.path().join("stamp.gif");
            let settings = ExportSettings {
                width: 320,
                stamp,
                ..Default::default()
            };
            let cancel = AtomicBool::new(false);
            export_to(&path, &out, &clips, settings, &cancel);
            image::open(out).unwrap().to_rgba8()
        };
        let plain = first(None);
        let stamped = first(Some(crate::state::Corner::TopRight));
        // The plate only darkens or whitens its own corner. The flat bars elsewhere stay put.
        let changed = |x0: u32, y0: u32| {
            let mut n = 0;
            for y in y0..y0 + 25 {
                for x in x0..x0 + 70 {
                    let (a, b) = (plain.get_pixel(x, y), stamped.get_pixel(x, y));
                    n += usize::from((0..3).any(|c| a[c].abs_diff(b[c]) > 60));
                }
            }
            n
        };
        assert!(changed(245, 0) > 300);
        assert!(changed(0, 60) < 20);
    }

    #[test]
    fn crop_uses_exact_source_pixels() {
        crate::media::init_ffmpeg().unwrap();
        let mut frame = VideoFrame::new(format::Pixel::RGBA, 100, 80);
        let stride = frame.stride(0);
        for y in 0..80 {
            for x in 0..100 {
                let i = y * stride + x * 4;
                frame.data_mut(0)[i..i + 4].copy_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        let mut cropper = Cropper::default();
        let area = Crop {
            x: 7,
            y: 11,
            w: 43,
            h: 33,
        };
        let output = cropper.extract(&frame, area).unwrap();
        assert_eq!(&output.data(0)[0..4], &[7, 11, 0, 255]);
        let i = 32 * output.stride(0) + 42 * 4;
        assert_eq!(&output.data(0)[i..i + 4], &[49, 43, 0, 255]);
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn export_rate_extremes_and_ping_pong() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let clips = vec![
            ClipRange {
                id: 1,
                start_us: 2_000_000,
                end_us: 2_500_000,
            },
            ClipRange {
                id: 2,
                start_us: 11_500_000,
                end_us: 12_000_000,
            },
        ];
        for (fps, loop_mode, expected) in [
            (1, LoopMode::Once, 2),
            (24, LoopMode::PingPong, 46),
            (50, LoopMode::Forever, 50),
        ] {
            let settings = ExportSettings {
                width: 240,
                fps,
                loop_mode,
                ..Default::default()
            };
            let out =
                std::env::temp_dir().join(format!("vgs-test-{}-{fps}.gif", std::process::id()));
            let (bytes, frames) = export_to(&path, &out, &clips, settings, &AtomicBool::new(false));
            assert!(bytes > 0);
            assert_eq!(frames, expected);
            let data = std::fs::read(&out).unwrap();
            let delays: Vec<u16> = data
                .windows(8)
                .filter(|w| w[..3] == [0x21, 0xf9, 0x04] && w[7] == 0)
                .map(|w| u16::from_le_bytes([w[4], w[5]]))
                .collect();
            assert_eq!(delays.len() as u64, expected);
            assert!(delays.iter().all(|&d| d >= 2));
            assert_eq!(
                delays.iter().sum::<u16>() as u64,
                (expected * 100 + fps as u64 / 2) / fps as u64
            );
            std::fs::remove_file(out).unwrap();
        }
    }
}
