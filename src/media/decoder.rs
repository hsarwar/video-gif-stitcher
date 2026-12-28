use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use ffmpeg_the_third as ffmpeg;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags as SwsFlags};
use ffmpeg::util::frame::video::Video as VideoFrame;

use crate::media::{
    DecodedFrame, ThumbnailFrame, VideoMeta, copy_rgba_packed, fit_width, frame_pts_sec, is_eagain,
    open_video_stream, seek_backward,
};
use crate::state::{ClipRange, LoopMode, PreviewMode};

const PREVIEW_MAX_WIDTH: u32 = 960;
const THUMB_WIDTH: u32 = 160;
const THUMB_COUNT: usize = 24;
const GIF_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum DecoderEvent {
    Opened(VideoMeta),
    Frame(DecodedFrame),
    GifCaching { progress: f32 },
    GifCacheReady,
    Thumbnail(ThumbnailFrame),
    PlaybackEnded,
    Error(String),
}

enum ControlMsg {
    Open(PathBuf),
    Seek,
    StepFrame(i32), // -1 or +1
    PlaySource,
    PlayGif {
        clips: Vec<ClipRange>,
        loop_mode: LoopMode,
        fps: u32,
        start_gif_time: f64,
    },
    Pause,
    UpdateGifSettings {
        clips: Vec<ClipRange>,
        loop_mode: LoopMode,
        fps: u32,
    },
    Shutdown,
}

/// Latest-wins seek slot with generation token so stale frames are dropped cleanly.
struct SharedSeek {
    pending: Mutex<Option<(f64, u64)>>,
}

struct WakeState {
    paused: Mutex<bool>,
    cv: Condvar,
}

pub struct VideoEngine {
    cmd_tx: Sender<ControlMsg>,
    evt_rx: Receiver<DecoderEvent>,
    latest_seek: Arc<SharedSeek>,
    seek_gen: Arc<AtomicU64>,
    cmd_seq: Arc<AtomicU64>,
    thumb_cancel: Arc<Mutex<Arc<AtomicBool>>>,
    playing_flag: Arc<AtomicBool>,
    wake: Arc<WakeState>,
    worker: Option<thread::JoinHandle<()>>,
}

impl VideoEngine {
    pub fn new(ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let latest_seek = Arc::new(SharedSeek {
            pending: Mutex::new(None),
        });
        let seek_gen = Arc::new(AtomicU64::new(0));
        let cmd_seq = Arc::new(AtomicU64::new(0));
        let thumb_cancel = Arc::new(Mutex::new(Arc::new(AtomicBool::new(false))));
        let playing_flag = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeState {
            paused: Mutex::new(true),
            cv: Condvar::new(),
        });

        let seek_clone = Arc::clone(&latest_seek);
        let gen_clone = Arc::clone(&seek_gen);
        let cmd_seq_clone = Arc::clone(&cmd_seq);
        let thumb_cancel_clone = Arc::clone(&thumb_cancel);
        let playing_clone = Arc::clone(&playing_flag);
        let wake_clone = Arc::clone(&wake);

        let worker = thread::Builder::new()
            .name("video-decoder".into())
            .spawn(move || {
                decoder_loop(
                    ctx,
                    cmd_rx,
                    evt_tx,
                    seek_clone,
                    gen_clone,
                    cmd_seq_clone,
                    thumb_cancel_clone,
                    playing_clone,
                    wake_clone,
                );
            })
            .expect("failed to spawn decoder thread");

        Self {
            cmd_tx,
            evt_rx,
            latest_seek,
            seek_gen,
            cmd_seq,
            thumb_cancel,
            playing_flag,
            wake,
            worker: Some(worker),
        }
    }

    pub fn current_seek_gen(&self) -> u64 {
        self.seek_gen.load(Ordering::SeqCst)
    }

    pub fn open(&self, path: PathBuf) {
        self.seek_gen.fetch_add(1, Ordering::SeqCst);
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut slot) = self.latest_seek.pending.lock() {
            *slot = None;
        }
        let _ = self.cmd_tx.send(ControlMsg::Open(path));
        self.notify();
    }

    pub fn seek(&self, sec: f64) -> u64 {
        let sgen = self.seek_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut slot) = self.latest_seek.pending.lock() {
            *slot = Some((sec, sgen));
        }
        let _ = self.cmd_tx.send(ControlMsg::Seek);
        self.notify();
        sgen
    }

    pub fn step_frame(&self, delta: i32) {
        self.seek_gen.fetch_add(1, Ordering::SeqCst);
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::StepFrame(delta));
        self.notify();
    }

    pub fn play_source(&self) {
        self.playing_flag.store(true, Ordering::SeqCst);
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::PlaySource);
        self.notify();
    }

    pub fn play_gif(
        &self,
        clips: Vec<ClipRange>,
        loop_mode: LoopMode,
        fps: u32,
        start_gif_time: f64,
    ) {
        self.playing_flag.store(true, Ordering::SeqCst);
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::PlayGif {
            clips,
            loop_mode,
            fps,
            start_gif_time,
        });
        self.notify();
    }

    pub fn update_gif_settings(&self, clips: Vec<ClipRange>, loop_mode: LoopMode, fps: u32) {
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::UpdateGifSettings {
            clips,
            loop_mode,
            fps,
        });
        self.notify();
    }

    pub fn pause(&self) {
        self.playing_flag.store(false, Ordering::SeqCst);
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::Pause);
        self.notify();
    }

    pub fn drain_events(&self) -> Vec<DecoderEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    pub fn cancel_thumbnails(&self) {
        if let Ok(guard) = self.thumb_cancel.lock() {
            guard.store(true, Ordering::SeqCst);
        }
    }

    fn notify(&self) {
        if let Ok(mut p) = self.wake.paused.lock() {
            *p = false;
            self.wake.cv.notify_one();
        }
    }
}

impl Drop for VideoEngine {
    fn drop(&mut self) {
        self.cancel_thumbnails();
        self.playing_flag.store(false, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::Shutdown);
        self.notify();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct OpenSession {
    ictx: ffmpeg::format::context::Input,
    stream_index: usize,
    decoder: ffmpeg::decoder::Video,
    meta: VideoMeta,
    scaler: Option<SwsContext>,
    scaler_cfg: (ffmpeg::format::Pixel, u32, u32, u32, u32),
    current_pts: f64,
    eof_reached: bool,
}

impl OpenSession {
    fn open(path: &PathBuf) -> Result<Self, String> {
        let (ictx, stream_index, decoder, meta) = open_video_stream(path)?;
        Ok(Self {
            ictx,
            stream_index,
            decoder,
            meta,
            scaler: None,
            scaler_cfg: (ffmpeg::format::Pixel::None, 0, 0, 0, 0),
            current_pts: 0.0,
            eof_reached: false,
        })
    }

    fn convert_to_rgba(
        &mut self,
        decoded: &VideoFrame,
        max_w: u32,
    ) -> Result<(u32, u32, Arc<Vec<u8>>), String> {
        let src_fmt = decoded.format();
        let src_w = decoded.width();
        let src_h = decoded.height();
        let (dst_w, dst_h) = fit_width(src_w, src_h, max_w);

        let cfg = (src_fmt, src_w, src_h, dst_w, dst_h);
        if self.scaler.is_none() || self.scaler_cfg != cfg {
            let sws = SwsContext::get(
                src_fmt,
                src_w,
                src_h,
                ffmpeg::format::Pixel::RGBA,
                dst_w,
                dst_h,
                SwsFlags::FAST_BILINEAR,
            )
            .map_err(|e| format!("Failed to create scaler: {e}"))?;
            self.scaler = Some(sws);
            self.scaler_cfg = cfg;
        }

        let mut rgba = VideoFrame::empty();
        let sws = self.scaler.as_mut().unwrap();
        sws.run(decoded, &mut rgba)
            .map_err(|e| format!("Frame scaling failed: {e}"))?;
        Ok((dst_w, dst_h, Arc::new(copy_rgba_packed(&rgba))))
    }

    fn decode_next_raw(&mut self, out: &mut VideoFrame) -> Result<bool, String> {
        loop {
            match self.decoder.receive_frame(out) {
                Ok(()) => return Ok(true),
                Err(ref e) if is_eagain(e) => {}
                Err(ffmpeg::Error::Eof) => return Ok(false),
                Err(e) => return Err(format!("Decode error: {e}")),
            }

            if self.eof_reached {
                let _ = self.decoder.send_eof();
                match self.decoder.receive_frame(out) {
                    Ok(()) => return Ok(true),
                    Err(ffmpeg::Error::Eof) => return Ok(false),
                    Err(ref e) if is_eagain(e) => return Ok(false),
                    Err(e) => return Err(format!("Flush decode error: {e}")),
                }
            }

            let mut found_packet = false;
            for (stream, packet) in self.ictx.packets().flatten() {
                if stream.index() == self.stream_index {
                    match self.decoder.send_packet(&packet) {
                        Ok(()) => {
                            found_packet = true;
                            break;
                        }
                        Err(ref e) if is_eagain(e) => {
                            found_packet = true;
                            break;
                        }
                        Err(e) => return Err(format!("Send packet error: {e}")),
                    }
                }
            }

            if !found_packet {
                self.eof_reached = true;
                let _ = self.decoder.send_eof();
            }
        }
    }

    fn seek_to_scaled(
        &mut self,
        target_sec: f64,
        max_w: u32,
        seek_gen: u64,
    ) -> Result<DecodedFrame, String> {
        let clamped = target_sec.clamp(0.0, self.meta.duration.max(0.0));
        seek_backward(&mut self.ictx, self.stream_index, &self.meta, clamped)?;
        self.decoder.flush();
        self.eof_reached = false;

        let mut decoded = VideoFrame::empty();
        let mut last_pts = clamped;
        let mut got_any = false;
        let frame_dur = 1.0 / self.meta.fps.max(1.0);
        let threshold = (clamped - frame_dur * 0.45).max(0.0);

        for _ in 0..600 {
            if !self.decode_next_raw(&mut decoded)? {
                break;
            }
            got_any = true;
            last_pts = frame_pts_sec(&decoded, self.meta.time_base, self.meta.start_time_sec);
            if last_pts >= threshold {
                break;
            }
        }

        if !got_any {
            return Err("Could not decode frame at requested timestamp".to_string());
        }

        self.current_pts = last_pts;
        let (w, h, pixels) = self.convert_to_rgba(&decoded, max_w)?;
        Ok(DecodedFrame {
            width: w,
            height: h,
            pixels,
            pts_sec: last_pts,
            gif_time_sec: None,
            clip_index: None,
            seek_gen,
        })
    }

    fn next_frame_scaled(
        &mut self,
        max_w: u32,
        seek_gen: u64,
    ) -> Result<Option<DecodedFrame>, String> {
        let mut decoded = VideoFrame::empty();
        if !self.decode_next_raw(&mut decoded)? {
            return Ok(None);
        }
        let pts = frame_pts_sec(&decoded, self.meta.time_base, self.meta.start_time_sec);
        self.current_pts = pts;
        let (w, h, pixels) = self.convert_to_rgba(&decoded, max_w)?;
        Ok(Some(DecodedFrame {
            width: w,
            height: h,
            pixels,
            pts_sec: pts,
            gif_time_sec: None,
            clip_index: None,
            seek_gen,
        }))
    }
}

struct GifPlayState {
    clips: Vec<ClipRange>,
    loop_mode: LoopMode,
    fps: u32,
    cache: Vec<DecodedFrame>,
    cache_index: usize,
    direction: i32,
    cache_ready: bool,
    preview_max_w: u32,
    play_anchor_wall: Instant,
    play_anchor_step: usize,
    playback_order_idx: usize,
}

impl GifPlayState {
    fn new(clips: Vec<ClipRange>, loop_mode: LoopMode, fps: u32, src_w: u32, src_h: u32) -> Self {
        let total_secs: f64 = clips
            .iter()
            .map(|c| ((c.end_us - c.start_us).max(0) as f64) / 1_000_000.0)
            .sum();
        let est_frames = (total_secs * fps.max(1) as f64).ceil().max(1.0);
        let aspect = if src_w > 0 && src_h > 0 {
            src_h as f64 / src_w as f64
        } else {
            9.0 / 16.0
        };
        let mut preview_max_w = 640u32;
        for w in [640u32, 540, 480, 360, 280] {
            let h = (w as f64 * aspect).round();
            if est_frames * (w as f64) * h * 4.0 <= GIF_CACHE_MAX_BYTES as f64 {
                preview_max_w = w;
                break;
            }
            preview_max_w = w;
        }
        Self {
            clips,
            loop_mode,
            fps: fps.max(1),
            cache: Vec::new(),
            cache_index: 0,
            direction: 1,
            cache_ready: false,
            preview_max_w,
            play_anchor_wall: Instant::now(),
            play_anchor_step: 0,
            playback_order_idx: 0,
        }
    }

    fn reset_cache(&mut self, src_w: u32, src_h: u32) {
        *self = Self::new(self.clips.clone(), self.loop_mode, self.fps, src_w, src_h);
    }
}

/// Sub-millisecond wall-clock sleep for Windows (avoids 15.6 ms `thread::sleep` jitter).
fn sleep_until(deadline: Instant) {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let rem = deadline - now;
        if rem > Duration::from_millis(16) {
            thread::sleep(rem - Duration::from_millis(14));
        } else if rem > Duration::from_millis(2) {
            thread::sleep(Duration::from_millis(1));
        } else {
            thread::yield_now();
        }
    }
}

/// Pre-decodes the entire stitched clip sequence at full CPU speed (no sleeping),
/// picking the frame closest to each target sample time for even cadence.
fn build_gif_cache(
    s: &mut OpenSession,
    gs: &mut GifPlayState,
    cmd_seq: &AtomicU64,
    start_cmd_seq: u64,
    evt_tx: &Sender<DecoderEvent>,
    ctx: &egui::Context,
    seek_gen: u64,
) -> bool {
    let fps = gs.fps.max(1);
    let step = 1.0 / (fps as f64);
    let total_secs: f64 = gs
        .clips
        .iter()
        .map(|c| ((c.end_us - c.start_us).max(0) as f64) / 1_000_000.0)
        .sum();
    let est_total = (total_secs * fps as f64).ceil().max(1.0) as usize;

    gs.cache.clear();
    let mut cache_bytes = 0usize;
    let mut gif_time = 0.0_f64;

    let _ = evt_tx.send(DecoderEvent::GifCaching { progress: 0.0 });
    ctx.request_repaint();

    for (clip_idx, clip) in gs.clips.iter().enumerate() {
        if cmd_seq.load(Ordering::Relaxed) != start_cmd_seq {
            return false;
        }
        let start = (clip.start_us as f64 / 1_000_000.0).clamp(0.0, s.meta.duration.max(0.0));
        let end = (clip.end_us as f64 / 1_000_000.0).clamp(start, s.meta.duration.max(0.0));
        if end - start < 0.05 {
            continue;
        }

        let Ok(first) = s.seek_to_scaled(start, gs.preview_max_w, seek_gen) else {
            continue;
        };
        let mut next_sample = start;
        let mut prev = first;

        loop {
            if cmd_seq.load(Ordering::Relaxed) != start_cmd_seq {
                return false;
            }
            if prev.pts_sec >= end || cache_bytes >= GIF_CACHE_MAX_BYTES {
                // Emit final sample if needed before leaving clip.
                if next_sample < end - 0.0001 && cache_bytes + prev.pixels.len() <= GIF_CACHE_MAX_BYTES {
                    cache_bytes += prev.pixels.len();
                    gs.cache.push(DecodedFrame {
                        width: prev.width,
                        height: prev.height,
                        pixels: Arc::clone(&prev.pixels),
                        pts_sec: prev.pts_sec,
                        gif_time_sec: Some(gif_time),
                        clip_index: Some(clip_idx),
                        seek_gen,
                    });
                    gif_time += step;
                }
                break;
            }

            let next = match s.next_frame_scaled(gs.preview_max_w, seek_gen) {
                Ok(Some(f)) => f,
                Ok(None) | Err(_) => {
                    if next_sample < end - 0.0001
                        && cache_bytes + prev.pixels.len() <= GIF_CACHE_MAX_BYTES
                    {
                        cache_bytes += prev.pixels.len();
                        gs.cache.push(DecodedFrame {
                            width: prev.width,
                            height: prev.height,
                            pixels: Arc::clone(&prev.pixels),
                            pts_sec: prev.pts_sec,
                            gif_time_sec: Some(gif_time),
                            clip_index: Some(clip_idx),
                            seek_gen,
                        });
                        gif_time += step;
                    }
                    break;
                }
            };

            // Choose whichever frame (prev or next) is CLOSEST to `next_sample`
            // so frame timing stays as smooth and even as possible.
            while next_sample < end - 0.0001 && next_sample <= next.pts_sec {
                let d_prev = (next_sample - prev.pts_sec).abs();
                let d_next = (next.pts_sec - next_sample).abs();
                let chosen = if d_prev <= d_next { &prev } else { &next };
                let bytes = chosen.pixels.len();
                if cache_bytes + bytes > GIF_CACHE_MAX_BYTES {
                    break;
                }
                cache_bytes += bytes;
                gs.cache.push(DecodedFrame {
                    width: chosen.width,
                    height: chosen.height,
                    pixels: Arc::clone(&chosen.pixels),
                    pts_sec: chosen.pts_sec,
                    gif_time_sec: Some(gif_time),
                    clip_index: Some(clip_idx),
                    seek_gen,
                });
                gif_time += step;
                next_sample += step;
            }

            if gs.cache.len() % 6 == 0 {
                let prog = (gs.cache.len() as f32 / est_total as f32).clamp(0.0, 0.99);
                let _ = evt_tx.send(DecoderEvent::GifCaching { progress: prog });
                ctx.request_repaint();
            }

            prev = next;
        }
    }

    gs.cache_ready = true;
    gs.cache_index = 0;
    gs.direction = 1;
    gs.playback_order_idx = 0;
    gs.play_anchor_wall = Instant::now();
    gs.play_anchor_step = 0;
    let _ = evt_tx.send(DecoderEvent::GifCacheReady);
    ctx.request_repaint();
    true
}

fn spawn_thumbnail_worker(
    path: PathBuf,
    meta: VideoMeta,
    cancel: Arc<AtomicBool>,
    evt_tx: Sender<DecoderEvent>,
    ctx: egui::Context,
) {
    let _ = thread::Builder::new()
        .name("thumb-worker".into())
        .spawn(move || {
            if meta.duration <= 0.0 {
                return;
            }
            let Ok((mut ictx, stream_index, mut decoder, _)) = open_video_stream(&path) else {
                return;
            };
            unsafe {
                (*decoder.as_mut_ptr()).skip_frame = ffmpeg::ffi::AVDiscard::NONKEY;
            }

            let mut scaler: Option<SwsContext> = None;
            let mut scaler_cfg = (ffmpeg::format::Pixel::None, 0u32, 0u32, 0u32, 0u32);
            let mut decoded = VideoFrame::empty();

            for i in 0..THUMB_COUNT {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let ratio = (i as f64 + 0.5) / (THUMB_COUNT as f64);
                let target_sec = (ratio * meta.duration).clamp(0.0, meta.duration);
                if seek_backward(&mut ictx, stream_index, &meta, target_sec).is_err() {
                    continue;
                }
                decoder.flush();

                let mut got = false;
                for _ in 0..60 {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    match decoder.receive_frame(&mut decoded) {
                        Ok(()) => {
                            got = true;
                            break;
                        }
                        Err(ref e) if is_eagain(e) => {}
                        Err(_) => break,
                    }
                    let mut sent = false;
                    for (stream, pkt) in ictx.packets().flatten() {
                        if stream.index() == stream_index {
                            let _ = decoder.send_packet(&pkt);
                            sent = true;
                            break;
                        }
                    }
                    if !sent {
                        break;
                    }
                }
                if !got {
                    continue;
                }

                let src_fmt = decoded.format();
                let src_w = decoded.width();
                let src_h = decoded.height();
                let (dst_w, dst_h) = fit_width(src_w, src_h, THUMB_WIDTH);
                let cfg = (src_fmt, src_w, src_h, dst_w, dst_h);
                if scaler.is_none() || scaler_cfg != cfg {
                    if let Ok(sws) = SwsContext::get(
                        src_fmt,
                        src_w,
                        src_h,
                        ffmpeg::format::Pixel::RGBA,
                        dst_w,
                        dst_h,
                        SwsFlags::FAST_BILINEAR,
                    ) {
                        scaler = Some(sws);
                        scaler_cfg = cfg;
                    } else {
                        continue;
                    }
                }

                let mut rgba = VideoFrame::empty();
                if scaler.as_mut().unwrap().run(&decoded, &mut rgba).is_ok() {
                    let pixels = copy_rgba_packed(&rgba);
                    if evt_tx
                        .send(DecoderEvent::Thumbnail(ThumbnailFrame {
                            index: i,
                            width: dst_w,
                            height: dst_h,
                            pixels,
                        }))
                        .is_err()
                    {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
}

fn decoder_loop(
    ctx: egui::Context,
    cmd_rx: Receiver<ControlMsg>,
    evt_tx: Sender<DecoderEvent>,
    latest_seek: Arc<SharedSeek>,
    seek_gen: Arc<AtomicU64>,
    cmd_seq: Arc<AtomicU64>,
    thumb_cancel_slot: Arc<Mutex<Arc<AtomicBool>>>,
    _playing_flag: Arc<AtomicBool>,
    wake: Arc<WakeState>,
) {
    let mut session: Option<OpenSession> = None;
    let mut mode = PreviewMode::Source;
    let mut playing = false;
    let mut gif_state: Option<GifPlayState> = None;
    let mut play_anchor_wall = Instant::now();
    let mut play_anchor_pts = 0.0_f64;

    loop {
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                ControlMsg::Open(path) => {
                    if let Ok(mut guard) = thumb_cancel_slot.lock() {
                        guard.store(true, Ordering::SeqCst);
                        *guard = Arc::new(AtomicBool::new(false));
                    }
                    playing = false;
                    mode = PreviewMode::Source;
                    gif_state = None;

                    match OpenSession::open(&path) {
                        Ok(mut s) => {
                            let meta = s.meta.clone();
                            let _ = evt_tx.send(DecoderEvent::Opened(meta.clone()));
                            let sgen = seek_gen.load(Ordering::SeqCst);
                            if let Ok(f) = s.seek_to_scaled(0.0, PREVIEW_MAX_WIDTH, sgen) {
                                let _ = evt_tx.send(DecoderEvent::Frame(f));
                            }
                            ctx.request_repaint();

                            let cancel = thumb_cancel_slot
                                .lock()
                                .map(|g| Arc::clone(&*g))
                                .unwrap_or_else(|_| Arc::new(AtomicBool::new(false)));
                            spawn_thumbnail_worker(
                                path,
                                meta,
                                cancel,
                                evt_tx.clone(),
                                ctx.clone(),
                            );
                            session = Some(s);
                        }
                        Err(e) => {
                            let _ = evt_tx.send(DecoderEvent::Error(e));
                            ctx.request_repaint();
                        }
                    }
                }
                ControlMsg::Seek => {}
                ControlMsg::StepFrame(delta) => {
                    playing = false;
                    if let Some(s) = session.as_mut() {
                        let sgen = seek_gen.load(Ordering::SeqCst);
                        let frame_dur = 1.0 / s.meta.fps.max(1.0);
                        let res = if delta > 0 {
                            match s.next_frame_scaled(PREVIEW_MAX_WIDTH, sgen) {
                                Ok(Some(f)) => Ok(f),
                                Ok(None) => s.seek_to_scaled(s.meta.duration, PREVIEW_MAX_WIDTH, sgen),
                                Err(e) => Err(e),
                            }
                        } else {
                            let target = (s.current_pts - frame_dur * 1.1).max(0.0);
                            s.seek_to_scaled(target, PREVIEW_MAX_WIDTH, sgen)
                        };
                        match res {
                            Ok(f) => {
                                let _ = evt_tx.send(DecoderEvent::Frame(f));
                            }
                            Err(e) => {
                                let _ = evt_tx.send(DecoderEvent::Error(e));
                            }
                        }
                        ctx.request_repaint();
                    }
                }
                ControlMsg::PlaySource => {
                    mode = PreviewMode::Source;
                    gif_state = None;
                    if let Some(s) = session.as_ref() {
                        playing = true;
                        play_anchor_wall = Instant::now();
                        play_anchor_pts = s.current_pts;
                    }
                }
                ControlMsg::PlayGif {
                    clips,
                    loop_mode,
                    fps,
                    start_gif_time,
                } => {
                    if !clips.is_empty() {
                        if let Some(s) = session.as_ref() {
                            mode = PreviewMode::Gif;
                            playing = true;
                            let reuse = gif_state.as_ref().is_some_and(|g| {
                                g.clips == clips && g.fps == fps.max(1) && g.cache_ready
                            });
                            if reuse {
                                let gs = gif_state.as_mut().unwrap();
                                gs.loop_mode = loop_mode;
                                gs.direction = 1;
                                let frame_step = 1.0 / (gs.fps as f64);
                                gs.cache_index = ((start_gif_time / frame_step).round() as usize)
                                    .min(gs.cache.len().saturating_sub(1));
                                gs.play_anchor_wall = Instant::now();
                                gs.play_anchor_step = 0;
                                gs.playback_order_idx = 0;
                            } else {
                                gif_state = Some(GifPlayState::new(
                                    clips,
                                    loop_mode,
                                    fps,
                                    s.meta.width,
                                    s.meta.height,
                                ));
                            }
                        }
                    }
                }
                ControlMsg::UpdateGifSettings {
                    clips,
                    loop_mode,
                    fps,
                } => {
                    if let Some(gs) = gif_state.as_mut() {
                        let needs_rebuild = gs.clips != clips || gs.fps != fps.max(1);
                        gs.clips = clips;
                        gs.loop_mode = loop_mode;
                        gs.fps = fps.max(1);
                        if needs_rebuild {
                            if let Some(s) = session.as_ref() {
                                gs.reset_cache(s.meta.width, s.meta.height);
                            }
                        }
                    }
                }
                ControlMsg::Pause => {
                    playing = false;
                }
                ControlMsg::Shutdown => {
                    should_exit = true;
                }
            }
        }
        if should_exit {
            return;
        }

        // Apply latest coalesced seek (exact generation token).
        let pending_seek = latest_seek.pending.lock().ok().and_then(|mut s| s.take());
        if let Some((target_sec, sgen)) = pending_seek {
            if let Some(s) = session.as_mut() {
                match s.seek_to_scaled(target_sec, PREVIEW_MAX_WIDTH, sgen) {
                    Ok(f) => {
                        play_anchor_wall = Instant::now();
                        play_anchor_pts = f.pts_sec;
                        let _ = evt_tx.send(DecoderEvent::Frame(f));
                    }
                    Err(e) => {
                        let _ = evt_tx.send(DecoderEvent::Error(e));
                    }
                }
                ctx.request_repaint();
            }
        }

        if !playing {
            if let Ok(mut p) = wake.paused.lock() {
                *p = true;
                let _ = wake.cv.wait_timeout(p, Duration::from_millis(50));
            }
            continue;
        }

        let Some(s) = session.as_mut() else {
            playing = false;
            continue;
        };

        match mode {
            PreviewMode::Source => {
                let sgen = seek_gen.load(Ordering::SeqCst);
                match s.next_frame_scaled(PREVIEW_MAX_WIDTH, sgen) {
                    Ok(Some(frame)) => {
                        let target_wall = play_anchor_wall
                            + Duration::from_secs_f64((frame.pts_sec - play_anchor_pts).max(0.0));
                        let now = Instant::now();
                        if target_wall > now {
                            let capped = target_wall.min(now + Duration::from_millis(120));
                            sleep_until(capped);
                        } else if now.duration_since(target_wall) > Duration::from_millis(250) {
                            play_anchor_wall = now;
                            play_anchor_pts = frame.pts_sec;
                        }
                        let _ = evt_tx.send(DecoderEvent::Frame(frame));
                        ctx.request_repaint();
                    }
                    Ok(None) => {
                        if let Ok(f) = s.seek_to_scaled(0.0, PREVIEW_MAX_WIDTH, sgen) {
                            play_anchor_wall = Instant::now();
                            play_anchor_pts = f.pts_sec;
                            let _ = evt_tx.send(DecoderEvent::Frame(f));
                            ctx.request_repaint();
                        } else {
                            playing = false;
                            let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                        }
                    }
                    Err(e) => {
                        playing = false;
                        let _ = evt_tx.send(DecoderEvent::Error(e));
                        ctx.request_repaint();
                    }
                }
            }
            PreviewMode::Gif => {
                let Some(gs) = gif_state.as_mut() else {
                    playing = false;
                    continue;
                };
                if gs.clips.is_empty() {
                    playing = false;
                    let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                    continue;
                }

                // Pre-build the full stitched cache at max speed (no sleep) once.
                let iter_cmd_seq = cmd_seq.load(Ordering::SeqCst);
                if !gs.cache_ready {
                    let sgen = seek_gen.load(Ordering::SeqCst);
                    if !build_gif_cache(s, gs, &cmd_seq, iter_cmd_seq, &evt_tx, &ctx, sgen) {
                        continue; // interrupted by a new command — handle it immediately
                    }
                    if gs.cache.is_empty() {
                        playing = false;
                        let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                        continue;
                    }
                }

                // Zero-copy, drift-free locked-FPS playback straight from RAM cache.
                let frame_step = Duration::from_secs_f64(1.0 / (gs.fps as f64));
                let target_wall = gs.play_anchor_wall + frame_step * (gs.play_anchor_step as u32);
                let now = Instant::now();
                if target_wall > now {
                    sleep_until(target_wall.min(now + Duration::from_millis(80)));
                    if cmd_seq.load(Ordering::Relaxed) != iter_cmd_seq {
                        continue;
                    }
                } else if now.duration_since(target_wall) > frame_step * 4 {
                    gs.play_anchor_wall = now;
                    gs.play_anchor_step = 0;
                }

                if let Some(frame) = gs.cache.get(gs.cache_index).cloned() {
                    let _ = evt_tx.send(DecoderEvent::Frame(frame));
                    ctx.request_repaint();
                }

                gs.play_anchor_step += 1;
                let last = gs.cache.len().saturating_sub(1);
                match gs.loop_mode {
                    LoopMode::Forever => {
                        gs.cache_index = if gs.cache_index >= last {
                            0
                        } else {
                            gs.cache_index + 1
                        };
                    }
                    LoopMode::PingPong => {
                        if gs.direction > 0 {
                            if gs.cache_index >= last {
                                gs.direction = -1;
                                gs.cache_index = last.saturating_sub(1);
                            } else {
                                gs.cache_index += 1;
                            }
                        } else if gs.cache_index == 0 {
                            gs.direction = 1;
                            gs.cache_index = 1.min(last);
                        } else {
                            gs.cache_index -= 1;
                        }
                    }
                    LoopMode::Once => {
                        if gs.cache_index >= last {
                            playing = false;
                            let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                            ctx.request_repaint();
                            continue;
                        }
                        gs.cache_index += 1;
                    }
                }
                let _ = gs.playback_order_idx;
            }
        }
    }
}
