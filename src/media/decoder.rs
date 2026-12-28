use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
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

#[derive(Debug, Clone)]
pub enum DecoderEvent {
    Opened(VideoMeta),
    Frame(DecodedFrame),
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

/// Latest-wins seek slot so fast timeline scrubbing skips stale positions.
struct SharedSeek {
    pending: Mutex<Option<f64>>,
}

struct WakeState {
    paused: Mutex<bool>,
    cv: Condvar,
}

pub struct VideoEngine {
    cmd_tx: Sender<ControlMsg>,
    evt_rx: Receiver<DecoderEvent>,
    latest_seek: Arc<SharedSeek>,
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
        let thumb_cancel = Arc::new(Mutex::new(Arc::new(AtomicBool::new(false))));
        let playing_flag = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeState {
            paused: Mutex::new(true),
            cv: Condvar::new(),
        });

        let seek_clone = Arc::clone(&latest_seek);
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
            thumb_cancel,
            playing_flag,
            wake,
            worker: Some(worker),
        }
    }

    pub fn open(&self, path: PathBuf) {
        if let Ok(mut slot) = self.latest_seek.pending.lock() {
            *slot = None;
        }
        let _ = self.cmd_tx.send(ControlMsg::Open(path));
        self.notify();
    }

    pub fn seek(&self, sec: f64) {
        if let Ok(mut slot) = self.latest_seek.pending.lock() {
            *slot = Some(sec);
        }
        let _ = self.cmd_tx.send(ControlMsg::Seek);
        self.notify();
    }

    pub fn step_frame(&self, delta: i32) {
        let _ = self.cmd_tx.send(ControlMsg::StepFrame(delta));
        self.notify();
    }

    pub fn play_source(&self) {
        self.playing_flag.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::PlaySource);
        self.notify();
    }

    pub fn play_gif(&self, clips: Vec<ClipRange>, loop_mode: LoopMode, fps: u32, start_gif_time: f64) {
        self.playing_flag.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::PlayGif {
            clips,
            loop_mode,
            fps,
            start_gif_time,
        });
        self.notify();
    }

    pub fn update_gif_settings(&self, clips: Vec<ClipRange>, loop_mode: LoopMode, fps: u32) {
        let _ = self.cmd_tx.send(ControlMsg::UpdateGifSettings {
            clips,
            loop_mode,
            fps,
        });
    }

    pub fn pause(&self) {
        self.playing_flag.store(false, Ordering::SeqCst);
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

    fn convert_to_rgba(&mut self, decoded: &VideoFrame, max_w: u32) -> Result<(u32, u32, Vec<u8>), String> {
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
        Ok((dst_w, dst_h, copy_rgba_packed(&rgba)))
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
                    Err(ref e) if is_eagain(e) => {
                        return Ok(false);
                    }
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

    fn seek_to(&mut self, target_sec: f64) -> Result<DecodedFrame, String> {
        let clamped = target_sec.clamp(0.0, self.meta.duration.max(0.0));
        seek_backward(&mut self.ictx, self.stream_index, &self.meta, clamped)?;
        self.decoder.flush();
        self.eof_reached = false;

        let mut decoded = VideoFrame::empty();
        let mut last_pts = clamped;
        let mut got_any = false;
        let frame_dur = 1.0 / self.meta.fps.max(1.0);
        // Allow small tolerance so we land on the frame at or just before target_sec.
        let threshold = (clamped - frame_dur * 0.45).max(0.0);

        // Guard against pathological streams with huge GOPs during scrub.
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
        let (w, h, pixels) = self.convert_to_rgba(&decoded, PREVIEW_MAX_WIDTH)?;
        Ok(DecodedFrame {
            width: w,
            height: h,
            pixels,
            pts_sec: last_pts,
            gif_time_sec: None,
            clip_index: None,
        })
    }

    fn next_frame(&mut self) -> Result<Option<DecodedFrame>, String> {
        let mut decoded = VideoFrame::empty();
        if !self.decode_next_raw(&mut decoded)? {
            return Ok(None);
        }
        let pts = frame_pts_sec(&decoded, self.meta.time_base, self.meta.start_time_sec);
        self.current_pts = pts;
        let (w, h, pixels) = self.convert_to_rgba(&decoded, PREVIEW_MAX_WIDTH)?;
        Ok(Some(DecodedFrame {
            width: w,
            height: h,
            pixels,
            pts_sec: pts,
            gif_time_sec: None,
            clip_index: None,
        }))
    }
}

struct GifPlayState {
    clips: Vec<ClipRange>,
    loop_mode: LoopMode,
    fps: u32,
    gif_time: f64,
    direction: f64,
    last_source_sec: f64,
}

impl GifPlayState {
    fn total_duration(&self) -> f64 {
        self.clips
            .iter()
            .map(|c| ((c.end_us - c.start_us).max(0) as f64) / 1_000_000.0)
            .sum()
    }

    fn map_time(&self, gt: f64) -> Option<(usize, f64)> {
        if self.clips.is_empty() {
            return None;
        }
        let mut acc = 0.0;
        for (i, c) in self.clips.iter().enumerate() {
            let start = c.start_us as f64 / 1_000_000.0;
            let len = ((c.end_us - c.start_us).max(0) as f64) / 1_000_000.0;
            if gt <= acc + len || i == self.clips.len() - 1 {
                return Some((i, start + (gt - acc).clamp(0.0, len)));
            }
            acc += len;
        }
        None
    }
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
            // Fast keyframe-only thumbnail decoding!
            unsafe {
                (*decoder.as_mut_ptr()).skip_frame =
                    ffmpeg::ffi::AVDiscard::NONKEY;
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
        // Drain all queued commands first so latest intent wins.
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                ControlMsg::Open(path) => {
                    // Cancel any in-flight thumbnail worker from previous video.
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
                            // Immediately decode frame 0 so the window is interactive right away.
                            if let Ok(f) = s.seek_to(0.0) {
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
                ControlMsg::Seek => {
                    // We read the coalesced latest_seek slot right below.
                }
                ControlMsg::StepFrame(delta) => {
                    playing = false;
                    if let Some(s) = session.as_mut() {
                        let frame_dur = 1.0 / s.meta.fps.max(1.0);
                        let res = if delta > 0 {
                            match s.next_frame() {
                                Ok(Some(f)) => Ok(f),
                                Ok(None) => s.seek_to(s.meta.duration),
                                Err(e) => Err(e),
                            }
                        } else {
                            let target = (s.current_pts - frame_dur * 1.1).max(0.0);
                            s.seek_to(target)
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
                    if !clips.is_empty() && session.is_some() {
                        mode = PreviewMode::Gif;
                        playing = true;
                        gif_state = Some(GifPlayState {
                            clips,
                            loop_mode,
                            fps: fps.max(1),
                            gif_time: start_gif_time,
                            direction: 1.0,
                            last_source_sec: -100.0,
                        });
                        play_anchor_wall = Instant::now();
                    }
                }
                ControlMsg::UpdateGifSettings {
                    clips,
                    loop_mode,
                    fps,
                } => {
                    if let Some(gs) = gif_state.as_mut() {
                        gs.clips = clips;
                        gs.loop_mode = loop_mode;
                        gs.fps = fps.max(1);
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

        // Apply latest coalesced seek if any.
        let pending_seek = latest_seek.pending.lock().ok().and_then(|mut s| s.take());
        if let Some(target_sec) = pending_seek {
            if let Some(s) = session.as_mut() {
                match s.seek_to(target_sec) {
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
                match s.next_frame() {
                    Ok(Some(frame)) => {
                        let target_wall =
                            play_anchor_wall + Duration::from_secs_f64((frame.pts_sec - play_anchor_pts).max(0.0));
                        let now = Instant::now();
                        if target_wall > now {
                            let wait = (target_wall - now).min(Duration::from_millis(120));
                            thread::sleep(wait);
                        } else if now.duration_since(target_wall) > Duration::from_millis(250) {
                            // Re-anchor if decoder temporarily fell behind.
                            play_anchor_wall = now;
                            play_anchor_pts = frame.pts_sec;
                        }
                        let _ = evt_tx.send(DecoderEvent::Frame(frame));
                        ctx.request_repaint();
                    }
                    Ok(None) => {
                        // Loop back to 0 at end of source video.
                        if let Ok(f) = s.seek_to(0.0) {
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
                let total = gs.total_duration();
                if total <= 0.05 {
                    playing = false;
                    let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                    continue;
                }

                let frame_step = 1.0 / (gs.fps as f64);
                let step_start = Instant::now();

                if let Some((clip_idx, src_sec)) = gs.map_time(gs.gif_time) {
                    let frame_res = if src_sec >= gs.last_source_sec
                        && src_sec - gs.last_source_sec <= frame_step * 2.5
                        && gs.direction > 0.0
                    {
                        match s.next_frame() {
                            Ok(Some(f)) => {
                                if f.pts_sec + frame_step * 0.5 < src_sec {
                                    s.seek_to(src_sec)
                                } else {
                                    Ok(f)
                                }
                            }
                            Ok(None) => s.seek_to(src_sec),
                            Err(e) => Err(e),
                        }
                    } else {
                        s.seek_to(src_sec)
                    };

                    gs.last_source_sec = src_sec;
                    if let Ok(mut frame) = frame_res {
                        frame.gif_time_sec = Some(gs.gif_time);
                        frame.clip_index = Some(clip_idx);
                        let _ = evt_tx.send(DecoderEvent::Frame(frame));
                        ctx.request_repaint();
                    }
                }

                // Advance gif_time according to loop mode.
                match gs.loop_mode {
                    LoopMode::Forever => {
                        gs.gif_time += frame_step;
                        if gs.gif_time >= total {
                            gs.gif_time = 0.0;
                            gs.last_source_sec = -100.0;
                        }
                    }
                    LoopMode::PingPong => {
                        gs.gif_time += frame_step * gs.direction;
                        if gs.gif_time >= total {
                            gs.gif_time = total;
                            gs.direction = -1.0;
                        } else if gs.gif_time <= 0.0 {
                            gs.gif_time = 0.0;
                            gs.direction = 1.0;
                        }
                    }
                    LoopMode::Once => {
                        gs.gif_time += frame_step;
                        if gs.gif_time >= total {
                            playing = false;
                            let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                            ctx.request_repaint();
                        }
                    }
                }

                let target_end = step_start + Duration::from_secs_f64(frame_step);
                let now = Instant::now();
                if target_end > now {
                    thread::sleep((target_end - now).min(Duration::from_millis(120)));
                }
            }
        }
    }
}
