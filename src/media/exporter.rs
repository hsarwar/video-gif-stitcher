use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use eframe::egui;
use ffmpeg_the_third as ffmpeg;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags as SwsFlags};
use ffmpeg::util::frame::video::Video as VideoFrame;
use ffmpeg::{codec, filter, format, Dictionary, Packet, Rational};

use crate::media::{frame_pts_sec, is_eagain, open_video_stream, seek_backward};
use crate::state::{ClipRange, ExportSettings, LoopMode};

#[derive(Debug, Clone)]
pub enum ExportEvent {
    Progress {
        fraction: f32,
        status: String,
    },
    Done {
        output_path: PathBuf,
        file_bytes: u64,
        frame_count: u64,
    },
    Cancelled,
    Error(String),
}

pub struct ExportJob {
    pub rx: Receiver<ExportEvent>,
    cancel: Arc<AtomicBool>,
    _handle: Option<thread::JoinHandle<()>>,
}

impl ExportJob {
    pub fn start(
        source_path: PathBuf,
        output_path: PathBuf,
        clips: Vec<ClipRange>,
        settings: ExportSettings,
        ctx: egui::Context,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel);

        let handle = thread::Builder::new()
            .name("gif-exporter".into())
            .spawn(move || {
                let res = run_export(
                    source_path,
                    output_path.clone(),
                    clips,
                    settings,
                    &cancel_clone,
                    &tx,
                    &ctx,
                );
                match res {
                    Ok(Some((bytes, frames))) => {
                        let _ = tx.send(ExportEvent::Done {
                            output_path,
                            file_bytes: bytes,
                            frame_count: frames,
                        });
                    }
                    Ok(None) => {
                        let _ = tx.send(ExportEvent::Cancelled);
                    }
                    Err(e) => {
                        let _ = tx.send(ExportEvent::Error(e));
                    }
                }
                ctx.request_repaint();
            })
            .expect("failed to spawn export thread");

        Self {
            rx,
            cancel,
            _handle: Some(handle),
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

fn send_progress(tx: &Sender<ExportEvent>, ctx: &egui::Context, fraction: f32, status: impl Into<String>) {
    let _ = tx.send(ExportEvent::Progress {
        fraction: fraction.clamp(0.0, 1.0),
        status: status.into(),
    });
    ctx.request_repaint();
}

/// Decodes and yields scaled `RGBA` frames at `fps` across all `clips` in exact order.
fn stream_clip_frames(
    source_path: &PathBuf,
    clips: &[ClipRange],
    dst_w: u32,
    dst_h: u32,
    fps: u32,
    cancel: &AtomicBool,
    mut on_frame: impl FnMut(VideoFrame, u64) -> Result<(), String>,
) -> Result<bool, String> {
    let (mut ictx, stream_index, mut decoder, meta) = open_video_stream(source_path)?;
    let mut scaler: Option<SwsContext> = None;
    let mut scaler_cfg = (format::Pixel::None, 0u32, 0u32);
    let step = 1.0 / (fps.max(1) as f64);
    let mut decoded = VideoFrame::empty();
    let mut emitted = 0u64;

    for clip in clips {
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
            if pts + step * 0.001 >= next_sample {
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
                    .run(&decoded, &mut scaled)
                    .map_err(|e| format!("Export scale error: {e}"))?;

                // Fill any missed sample slots cleanly for VFR / low-fps sources.
                while next_sample <= pts.min(end) + step * 0.001 && next_sample < end - 0.0001 {
                    let mut copy = VideoFrame::empty();
                    unsafe {
                        let rc = ffmpeg::ffi::av_frame_ref(copy.as_mut_ptr(), scaled.as_ptr());
                        if rc < 0 {
                            return Err("Failed to reference scaled frame".to_string());
                        }
                    }
                    on_frame(copy, emitted)?;
                    emitted += 1;
                    next_sample += step;
                }
                last_scaled = Some(scaled);
            }

            if pts >= end {
                break 'clip;
            }
        }

        // Flush remaining slot if the source clip ended just short of `end`.
        if emitted == 0 {
            if let Some(scaled) = last_scaled.take() {
                on_frame(scaled, emitted)?;
                emitted += 1;
            }
        }
    }

    Ok(true)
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
    let v_args = format!("video_size={w}x{h}:pix_fmt={rgba_name}:time_base=1/{fps}:pixel_aspect=1/1");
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

pub fn run_export_headless(
    source_path: PathBuf,
    output_path: PathBuf,
    clips: Vec<ClipRange>,
    settings: ExportSettings,
    cancel: &AtomicBool,
) -> Result<(u64, u64), String> {
    let (tx, _rx) = mpsc::channel();
    let ctx = egui::Context::default();
    match run_export(source_path, output_path, clips, settings, cancel, &tx, &ctx)? {
        Some(res) => Ok(res),
        None => Err("Export cancelled".to_string()),
    }
}

fn run_export(
    source_path: PathBuf,
    output_path: PathBuf,
    clips: Vec<ClipRange>,
    settings: ExportSettings,
    cancel: &AtomicBool,
    tx: &Sender<ExportEvent>,
    ctx: &egui::Context,
) -> Result<Option<(u64, u64)>, String> {
    if clips.is_empty() {
        return Err("No clips selected for export".to_string());
    }

    // Read source dimensions once for exact target sizing.
    let (_, _, _, meta) = open_video_stream(&source_path)?;
    let (dst_w, dst_h) = settings.resolved_dims(meta.width, meta.height);
    let fps = settings.fps.max(1);
    let total_clip_secs: f64 = clips
        .iter()
        .map(|c| ((c.end_us - c.start_us).max(0) as f64) / 1_000_000.0)
        .sum();
    let est_base_frames = (total_clip_secs * fps as f64).round().max(1.0) as u64;
    let est_encode_frames = if settings.loop_mode == LoopMode::PingPong {
        est_base_frames * 2
    } else {
        est_base_frames
    };

    // --- PASS 1: Generate optimal global palette (streaming, constant RAM) ---
    send_progress(tx, ctx, 0.02, "Pass 1/2: Analyzing frames & building GIF palette...");
    let mut pal_graph = build_palette_graph(dst_w, dst_h, fps, settings)?;

    let mut pass1_count = 0u64;
    let ok = stream_clip_frames(&source_path, &clips, dst_w, dst_h, fps, cancel, |mut frame, idx| {
        frame.set_pts(Some(idx as i64));
        let mut pal_in = pal_graph.get("in").ok_or("Missing palette input")?;
        pal_in
            .source()
            .add(&frame)
            .map_err(|e| format!("Palette feed error: {e}"))?;
        pass1_count = idx + 1;
        if idx % 5 == 0 {
            let frac = 0.02 + 0.42 * (pass1_count as f32 / est_base_frames as f32).min(1.0);
            send_progress(
                tx,
                ctx,
                frac,
                format!("Pass 1/2: Building palette ({pass1_count} / ~{est_base_frames} frames)..."),
            );
        }
        Ok(())
    })?;
    if !ok {
        return Ok(None);
    }

    pal_graph
        .get("in")
        .ok_or("Missing palette input")?
        .source()
        .flush()
        .map_err(|e| format!("Palette flush error: {e}"))?;
    let mut palette_frame = VideoFrame::empty();
    pal_graph
        .get("out")
        .ok_or("Missing palette output")?
        .sink()
        .frame(&mut palette_frame)
        .map_err(|e| format!("Failed to extract generated palette: {e}"))?;
    palette_frame.set_pts(Some(0));

    // --- PASS 2: Encode stitched GIF frames using generated palette ---
    send_progress(tx, ctx, 0.46, "Pass 2/2: Opening GIF encoder...");
    let mut use_graph = build_paletteuse_graph(dst_w, dst_h, fps, settings)?;
    use_graph
        .get("palette")
        .ok_or("Missing palette buffer")?
        .source()
        .add(&palette_frame)
        .map_err(|e| format!("Failed to load palette into filtergraph: {e}"))?;
    use_graph
        .get("palette")
        .ok_or("Missing palette buffer")?
        .source()
        .flush()
        .map_err(|e| format!("Failed to finalize palette buffer: {e}"))?;

    let gif_codec = ffmpeg::encoder::find(codec::Id::GIF)
        .ok_or_else(|| "FFmpeg GIF encoder not available".to_string())?;

    // Write to a temp file in the destination folder and atomically replace `output_path`
    // so overwriting an existing file either succeeds cleanly or reports a clear error
    // (e.g. if the target GIF is locked by another app) without corrupting the original.
    let tmp_path = output_path.with_file_name(format!(
        ".vgs_tmp_{}.gif",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp_path);
    let mut octx = format::output(&tmp_path)
        .map_err(|e| format!("Could not create temp output '{}': {e}", tmp_path.display()))?;

    let mut enc_ctx = codec::context::Context::new_with_codec(gif_codec)
        .encoder()
        .video()
        .map_err(|e| format!("Failed to create GIF video encoder: {e}"))?;
    enc_ctx.set_width(dst_w);
    enc_ctx.set_height(dst_h);
    enc_ctx.set_format(format::Pixel::PAL8);
    enc_ctx.set_time_base(Rational::new(1, fps as i32));
    enc_ctx.set_frame_rate(Some(Rational::new(fps as i32, 1)));

    let mut encoder = enc_ctx
        .open()
        .map_err(|e| format!("Failed to open GIF encoder: {e}"))?;

    let mut out_stream = octx
        .add_stream(gif_codec)
        .map_err(|e| format!("Failed to add GIF output stream: {e}"))?;
    out_stream.set_time_base(Rational::new(1, fps as i32));
    out_stream.set_avg_frame_rate(Rational::new(fps as i32, 1));
    unsafe {
        let rc = ffmpeg::ffi::avcodec_parameters_from_context(
            (*out_stream.as_mut_ptr()).codecpar,
            encoder.as_ptr(),
        );
        if rc < 0 {
            return Err("Failed to copy GIF encoder parameters to output stream".to_string());
        }
    }
    let out_stream_idx = out_stream.index();

    // FFmpeg GIF muxer: loop=0 means infinite loop, loop=-1 means play once.
    let mut mux_opts = Dictionary::new();
    match settings.loop_mode {
        LoopMode::Forever | LoopMode::PingPong => mux_opts.set("loop", "0"),
        LoopMode::Once => mux_opts.set("loop", "-1"),
    }
    octx.write_header_with(mux_opts)
        .map_err(|e| format!("Failed to write GIF header: {e}"))?;

    let out_tb = octx.stream(out_stream_idx).unwrap().time_base();
    let enc_tb = Rational::new(1, fps as i32);

    let mut packet = Packet::empty();
    let mut drain_encoder = |enc: &mut ffmpeg::encoder::Video,
                             octx: &mut format::context::Output|
     -> Result<(), String> {
        while enc.receive_packet(&mut packet).is_ok() {
            packet.set_stream(out_stream_idx);
            packet.rescale_ts(enc_tb, out_tb);
            packet
                .write_interleaved(octx)
                .map_err(|e| format!("Failed writing GIF packet: {e}"))?;
        }
        Ok(())
    };

    let mut encoded_frames = 0u64;
    let mut reverse_cache: Vec<VideoFrame> = Vec::new();
    let keep_reverse = settings.loop_mode == LoopMode::PingPong;

    let mut push_and_encode =
        |mut frame: VideoFrame,
         use_graph: &mut filter::Graph,
         encoder: &mut ffmpeg::encoder::Video,
         octx: &mut format::context::Output,
         encoded_frames: &mut u64|
         -> Result<(), String> {
            frame.set_pts(Some(*encoded_frames as i64));
            use_graph
                .get("video")
                .ok_or("Missing video buffer")?
                .source()
                .add(&frame)
                .map_err(|e| format!("paletteuse input error: {e}"))?;

            let mut pal8 = VideoFrame::empty();
            while use_graph
                .get("out")
                .ok_or("Missing filter output")?
                .sink()
                .frame(&mut pal8)
                .is_ok()
            {
                pal8.set_pts(Some(*encoded_frames as i64));
                encoder
                    .send_frame(&pal8)
                    .map_err(|e| format!("GIF encode frame error: {e}"))?;
                drain_encoder(encoder, octx)?;
                *encoded_frames += 1;
                if *encoded_frames % 4 == 0 {
                    let frac = 0.46
                        + 0.50 * (*encoded_frames as f32 / est_encode_frames as f32).min(1.0);
                    send_progress(
                        tx,
                        ctx,
                        frac,
                        format!("Pass 2/2: Encoding GIF ({encoded_frames} / ~{est_encode_frames} frames)..."),
                    );
                }
            }
            Ok(())
        };

    let ok = stream_clip_frames(&source_path, &clips, dst_w, dst_h, fps, cancel, |frame, _| {
        if keep_reverse {
            reverse_cache.push(clone_frame_ref(&frame)?);
        }
        push_and_encode(frame, &mut use_graph, &mut encoder, &mut octx, &mut encoded_frames)
    })?;
    if !ok {
        return Ok(None);
    }

    // Reverse leg for seamless Ping-Pong loop (skip duplicate endpoints).
    if keep_reverse && reverse_cache.len() > 2 {
        for frame in reverse_cache.into_iter().rev().skip(1) {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            push_and_encode(frame, &mut use_graph, &mut encoder, &mut octx, &mut encoded_frames)?;
        }
    }

    // Flush filtergraph & encoder.
    if let Some(mut c) = use_graph.get("video") {
        let _ = c.source().flush();
    }
    let mut pal8 = VideoFrame::empty();
    while use_graph
        .get("out")
        .ok_or("Missing filter output")?
        .sink()
        .frame(&mut pal8)
        .is_ok()
    {
        pal8.set_pts(Some(encoded_frames as i64));
        encoder
            .send_frame(&pal8)
            .map_err(|e| format!("GIF encode flush frame error: {e}"))?;
        drain_encoder(&mut encoder, &mut octx)?;
        encoded_frames += 1;
    }

    encoder
        .send_eof()
        .map_err(|e| format!("GIF encoder EOF error: {e}"))?;
    drain_encoder(&mut encoder, &mut octx)?;

    octx.write_trailer()
        .map_err(|e| format!("Failed to write GIF trailer: {e}"))?;
    drop(octx);

    // Replace existing destination cleanly.
    if output_path.exists() {
        if let Err(e) = std::fs::remove_file(&output_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!(
                "Cannot overwrite '{}': {e} (is it open in another app?)",
                output_path.display()
            ));
        }
    }
    std::fs::rename(&tmp_path, &output_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("Failed to save '{}': {e}", output_path.display())
    })?;

    let bytes = std::fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
    send_progress(tx, ctx, 1.0, "Export complete!");
    Ok(Some((bytes, encoded_frames)))
}
