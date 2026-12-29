use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags as SwsFlags};
use ffmpeg::util::frame::video::Video as VideoFrame;
use ffmpeg_the_third as ffmpeg;

use crate::media::{
    DecodedFrame, VideoMeta, copy_rgba_packed, fit_width, frame_pts_sec, is_eagain,
    open_video_stream, seek_backward,
};
use crate::state::{ClipRange, LoopMode, PreviewMode, Sampling};

const PREVIEW_MAX_WIDTH: u32 = 1280;
const GIF_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum DecoderEvent {
    Opened(VideoMeta),
    Frame(DecodedFrame),
    GifCaching { progress: f32 },
    GifCacheReady,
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
        rate: Sampling,
        start_gif_time: f64,
    },
    Pause,
    UpdateGifSettings {
        clips: Vec<ClipRange>,
        loop_mode: LoopMode,
        rate: Sampling,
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
        let playing_flag = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeState {
            paused: Mutex::new(true),
            cv: Condvar::new(),
        });

        let seek_clone = Arc::clone(&latest_seek);
        let gen_clone = Arc::clone(&seek_gen);
        let cmd_seq_clone = Arc::clone(&cmd_seq);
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
        rate: Sampling,
        start_gif_time: f64,
    ) {
        self.playing_flag.store(true, Ordering::SeqCst);
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::PlayGif {
            clips,
            loop_mode,
            rate,
            start_gif_time,
        });
        self.notify();
    }

    pub fn update_gif_settings(&self, clips: Vec<ClipRange>, loop_mode: LoopMode, rate: Sampling) {
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::UpdateGifSettings {
            clips,
            loop_mode,
            rate,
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

    fn notify(&self) {
        if let Ok(mut p) = self.wake.paused.lock() {
            *p = false;
            self.wake.cv.notify_one();
        }
    }
}

impl Drop for VideoEngine {
    fn drop(&mut self) {
        self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        self.playing_flag.store(false, Ordering::SeqCst);
        let _ = self.cmd_tx.send(ControlMsg::Shutdown);
        self.notify();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

pub(super) struct OpenSession {
    ictx: ffmpeg::format::context::Input,
    stream_index: usize,
    decoder: ffmpeg::decoder::Video,
    pub(super) meta: VideoMeta,
    scaler: Option<SwsContext>,
    scaler_cfg: (ffmpeg::format::Pixel, u32, u32, u32, u32),
    current_pts: f64,
    eof_reached: bool,
}

impl OpenSession {
    pub(super) fn open(path: &PathBuf) -> Result<Self, String> {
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

    pub(super) fn convert_to_rgba(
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
                SwsFlags::LANCZOS,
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

    pub(super) fn decode_next_raw(&mut self, out: &mut VideoFrame) -> Result<bool, String> {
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

    pub(super) fn seek_before(&mut self, target_sec: f64) -> Result<(), String> {
        seek_backward(&mut self.ictx, self.stream_index, &self.meta, target_sec)?;
        self.decoder.flush();
        self.eof_reached = false;
        Ok(())
    }

    fn seek_to_scaled(
        &mut self,
        target_sec: f64,
        max_w: u32,
        seek_gen: u64,
    ) -> Result<DecodedFrame, String> {
        let clamped = target_sec.clamp(0.0, self.meta.duration.max(0.0));
        self.seek_before(clamped)?;

        let mut decoded = VideoFrame::empty();
        let mut last_pts = clamped;
        let mut last_frame = VideoFrame::empty();
        let mut got_any = false;
        let frame_dur = 1.0 / self.meta.fps.max(1.0);
        let threshold = (clamped - frame_dur * 0.45).max(0.0);

        loop {
            // receive_frame clears its output on EOF. Retain the last good
            // image when seeking to the exact end of the video.
            if !self.decode_next_raw(&mut decoded)? {
                break;
            }
            std::mem::swap(&mut decoded, &mut last_frame);
            got_any = true;
            last_pts = frame_pts_sec(&last_frame, self.meta.time_base, self.meta.start_time_sec);
            if last_pts >= threshold {
                break;
            }
        }

        if !got_any {
            return Err("Could not decode frame at requested timestamp".to_string());
        }

        self.current_pts = last_pts;
        let (w, h, pixels) = self.convert_to_rgba(&last_frame, max_w)?;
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
    rate: Sampling,
    cache: Vec<DecodedFrame>,
    cache_index: usize,
    direction: i32,
    cache_ready: bool,
    buffer_capacity: usize,
    stream: Option<Receiver<Result<DecodedFrame, String>>>,
    play_anchor_wall: Instant,
    play_anchor_step: usize,
    start_time: f64,
}

impl GifPlayState {
    fn new(
        clips: Vec<ClipRange>,
        loop_mode: LoopMode,
        rate: Sampling,
        src_w: u32,
        src_h: u32,
    ) -> Self {
        // Keep the same pixel grid and resampling filter for both playback modes.
        // For long sequences, bound the number of frames, never their resolution.
        let (w, h) = fit_width(src_w, src_h, PREVIEW_MAX_WIDTH);
        let buffer_capacity = (GIF_CACHE_MAX_BYTES / (w as usize * h as usize * 4)).max(1);
        Self {
            clips,
            loop_mode,
            rate,
            cache: Vec::new(),
            cache_index: 0,
            direction: 1,
            cache_ready: false,
            buffer_capacity,
            stream: None,
            play_anchor_wall: Instant::now(),
            play_anchor_step: 0,
            start_time: 0.0,
        }
    }

    fn needs_stream(&self) -> bool {
        self.rate.counts(self.clips.iter().copied()).sum::<u64>() > self.buffer_capacity as u64
    }

    fn start_stream(&mut self, path: PathBuf) {
        let (tx, rx) = mpsc::sync_channel(self.buffer_capacity.min(16));
        let clips = self.clips.clone();
        let rate = self.rate;
        let repeat = self.loop_mode == LoopMode::Forever;
        let mut from = self.start_time;
        self.stream = Some(rx);
        self.play_anchor_step = 0;
        thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                let mut session = OpenSession::open(&path)?;
                loop {
                    let complete = sample_sequence(&mut session, &clips, rate, from, 0, |frame| {
                        tx.send(Ok(frame)).is_ok()
                    })?;
                    if !complete || !repeat {
                        break;
                    }
                    from = 0.0;
                }
                Ok(())
            })();
            if let Err(e) = result {
                let _ = tx.send(Err(e));
            }
        });
    }

    fn restart(&mut self, time: f64) {
        self.cache_index = self
            .cache
            .partition_point(|f| f.gif_time_sec.unwrap_or_default() < time - 1e-7)
            .min(self.cache.len().saturating_sub(1));
        self.direction = 1;
        self.play_anchor_wall = Instant::now();
        self.play_anchor_step = 0;
    }

    fn reset_cache(&mut self, src_w: u32, src_h: u32) {
        *self = Self::new(self.clips.clone(), self.loop_mode, self.rate, src_w, src_h);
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

/// A shared sampler makes a cached short loop and a streaming long sequence
/// display the same source pixels at any given cut.
fn sample_sequence(
    s: &mut OpenSession,
    clips: &[ClipRange],
    rate: Sampling,
    from: f64,
    seek_gen: u64,
    mut emit: impl FnMut(DecodedFrame) -> bool,
) -> Result<bool, String> {
    let mut elapsed = 0.0;
    let counts = rate.counts(clips.iter().copied());
    for (clip_idx, (clip, slots)) in clips.iter().zip(counts).enumerate() {
        let start = clip.start_us as f64 / 1_000_000.0;
        let end = clip.end_us as f64 / 1_000_000.0;
        let first = ((from - elapsed) / rate.step() - 1e-6).ceil().max(0.0) as u64;
        if first >= slots {
            elapsed += end - start;
            continue;
        }
        let mut prev = s.seek_to_scaled(
            start + first as f64 * rate.step(),
            PREVIEW_MAX_WIDTH,
            seek_gen,
        )?;
        let mut next = s.next_frame_scaled(PREVIEW_MAX_WIDTH, seek_gen)?;
        for slot in first..slots {
            let offset = slot as f64 * rate.step();
            let target = start + offset;
            while let Some(f) = next.as_ref() {
                if f.pts_sec >= end - 1e-7 || f.pts_sec > target {
                    break;
                }
                prev = next.take().unwrap();
                next = s.next_frame_scaled(PREVIEW_MAX_WIDTH, seek_gen)?;
            }
            let mut frame = next
                .as_ref()
                .filter(|f| f.pts_sec < end - 1e-7 && f.pts_sec - target < target - prev.pts_sec)
                .unwrap_or(&prev)
                .clone();
            frame.gif_time_sec = Some(elapsed + offset);
            frame.clip_index = Some(clip_idx);
            if !emit(frame) {
                return Ok(false);
            }
        }
        elapsed += end - start;
    }
    Ok(true)
}

fn build_gif_cache(
    s: &mut OpenSession,
    gs: &mut GifPlayState,
    cmd_seq: &AtomicU64,
    start_cmd_seq: u64,
    evt_tx: &Sender<DecoderEvent>,
    ctx: &egui::Context,
    seek_gen: u64,
) -> bool {
    let est_total: u64 = gs.rate.counts(gs.clips.iter().copied()).sum();
    gs.cache.clear();
    let _ = evt_tx.send(DecoderEvent::GifCaching { progress: 0.0 });
    ctx.request_repaint();
    let result = sample_sequence(s, &gs.clips, gs.rate, 0.0, seek_gen, |frame| {
        if cmd_seq.load(Ordering::Relaxed) != start_cmd_seq {
            return false;
        }
        gs.cache.push(frame);
        if gs.cache.len().is_multiple_of(12) {
            let progress = gs.cache.len() as f32 / est_total as f32;
            let _ = evt_tx.send(DecoderEvent::GifCaching { progress });
            ctx.request_repaint();
        }
        true
    });
    if cmd_seq.load(Ordering::Relaxed) != start_cmd_seq || matches!(result, Ok(false)) {
        gs.cache.clear();
        return false;
    }
    if let Err(error) = result {
        gs.cache.clear();
        let _ = evt_tx.send(DecoderEvent::Error(error));
    }
    gs.cache_ready = !gs.cache.is_empty();
    gs.restart(gs.start_time);
    let _ = evt_tx.send(DecoderEvent::GifCacheReady);
    ctx.request_repaint();
    true
}

fn decoder_loop(
    ctx: egui::Context,
    cmd_rx: Receiver<ControlMsg>,
    evt_tx: Sender<DecoderEvent>,
    latest_seek: Arc<SharedSeek>,
    seek_gen: Arc<AtomicU64>,
    cmd_seq: Arc<AtomicU64>,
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
                    playing = false;
                    mode = PreviewMode::Source;
                    gif_state = None;

                    match OpenSession::open(&path) {
                        Ok(mut s) => {
                            let _ = evt_tx.send(DecoderEvent::Opened(s.meta.clone()));
                            let sgen = seek_gen.load(Ordering::SeqCst);
                            if let Ok(f) = s.seek_to_scaled(0.0, PREVIEW_MAX_WIDTH, sgen) {
                                let _ = evt_tx.send(DecoderEvent::Frame(f));
                            }
                            ctx.request_repaint();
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
                                Ok(None) => {
                                    s.seek_to_scaled(s.meta.duration, PREVIEW_MAX_WIDTH, sgen)
                                }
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
                    rate,
                    start_gif_time,
                } => {
                    if !clips.is_empty() {
                        if let Some(s) = session.as_ref() {
                            mode = PreviewMode::Gif;
                            playing = true;
                            let reuse = gif_state.as_ref().is_some_and(|g| {
                                g.clips == clips && g.rate == rate && g.cache_ready
                            });
                            if reuse {
                                let gs = gif_state.as_mut().unwrap();
                                gs.loop_mode = loop_mode;
                                gs.restart(start_gif_time);
                            } else {
                                let mut state = GifPlayState::new(
                                    clips,
                                    loop_mode,
                                    rate,
                                    s.meta.width,
                                    s.meta.height,
                                );
                                state.start_time = start_gif_time;
                                gif_state = Some(state);
                            }
                        }
                    }
                }
                ControlMsg::UpdateGifSettings {
                    clips,
                    loop_mode,
                    rate,
                } => {
                    if let Some(gs) = gif_state.as_mut() {
                        let needs_rebuild = gs.clips != clips || gs.rate != rate;
                        gs.clips = clips;
                        gs.loop_mode = loop_mode;
                        gs.rate = rate;
                        if !needs_rebuild {
                            gs.play_anchor_wall = Instant::now();
                            gs.play_anchor_step = 0;
                        }
                        if needs_rebuild {
                            if let Some(s) = session.as_ref() {
                                gs.reset_cache(s.meta.width, s.meta.height);
                            }
                        }
                    }
                }
                ControlMsg::Pause => {
                    if let Some(gs) = &mut gif_state {
                        gs.stream = None;
                    }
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

                let iter_cmd_seq = cmd_seq.load(Ordering::SeqCst);
                if !gs.cache_ready && gs.stream.is_none() && gs.needs_stream() {
                    gs.start_stream(s.meta.path.clone());
                    let _ = evt_tx.send(DecoderEvent::GifCacheReady);
                    ctx.request_repaint();
                }
                if !gs.cache_ready && gs.stream.is_none() {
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

                // Schedule both paths against the same wall clock.
                let frame_step = Duration::from_secs_f64(1.0 / (gs.rate.fps as f64));
                let target_wall = gs.play_anchor_wall + frame_step * (gs.play_anchor_step as u32);
                let now = Instant::now();
                if target_wall > now {
                    // Poll commands during long frame holds, never display a frame early.
                    if target_wall - now > Duration::from_millis(40) {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    sleep_until(target_wall);
                    if cmd_seq.load(Ordering::Relaxed) != iter_cmd_seq {
                        continue;
                    }
                } else if now.duration_since(target_wall) > frame_step * 4 {
                    gs.play_anchor_wall = now;
                    gs.play_anchor_step = 0;
                }

                if let Some(stream) = &gs.stream {
                    match stream.recv_timeout(Duration::from_millis(12)) {
                        Ok(Ok(mut frame)) => {
                            if gs.play_anchor_step == 0 {
                                gs.play_anchor_wall = Instant::now();
                            }
                            if cmd_seq.load(Ordering::Relaxed) != iter_cmd_seq {
                                continue;
                            }
                            frame.seek_gen = seek_gen.load(Ordering::SeqCst);
                            let _ = evt_tx.send(DecoderEvent::Frame(frame));
                            gs.play_anchor_step += 1;
                            ctx.request_repaint();
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        error => {
                            if let Ok(Err(e)) = error {
                                let _ = evt_tx.send(DecoderEvent::Error(e));
                            }
                            playing = false;
                            let _ = evt_tx.send(DecoderEvent::PlaybackEnded);
                            ctx.request_repaint();
                        }
                    }
                    continue;
                }
                if let Some(mut frame) = gs.cache.get(gs.cache_index).cloned() {
                    frame.seek_gen = seek_gen.load(Ordering::SeqCst);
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
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_portrait_preview_uses_bounded_buffer() {
        let clips = vec![ClipRange {
            id: 1,
            start_us: 0,
            end_us: 90_000_000,
        }];
        let gs = GifPlayState::new(
            clips,
            LoopMode::Forever,
            Sampling {
                fps: 60,
                speed_pct: 100,
            },
            1080,
            1920,
        );
        assert!(gs.needs_stream());
        let (w, h) = fit_width(1080, 1920, PREVIEW_MAX_WIDTH);
        assert_eq!(w, 1080);
        assert!(w as usize * h as usize * 4 * gs.buffer_capacity <= GIF_CACHE_MAX_BYTES);
    }

    #[test]
    #[ignore = "Set VGS_TEST_AV to the 720p fractional-rate test video"]
    fn streamed_preview_matches_source_pixels() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_AV").unwrap());
        let mut s = OpenSession::open(&path).unwrap();
        let source = s.seek_to_scaled(0.0, PREVIEW_MAX_WIDTH, 0).unwrap();
        let clips = vec![ClipRange {
            id: 1,
            start_us: 0,
            end_us: 3_800_000,
        }];
        let mut gs = GifPlayState::new(
            clips,
            LoopMode::Forever,
            Sampling {
                fps: 30,
                speed_pct: 100,
            },
            1280,
            720,
        );
        assert!(gs.needs_stream());
        gs.start_stream(path);
        let frame = gs
            .stream
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!((frame.width, frame.height), (1280, 720));
        assert!(frame.pixels == source.pixels);
    }
    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn preview_cadence_cuts_and_eof() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let mut session = OpenSession::open(&path).unwrap();
        let frame = session.seek_to_scaled(12.0, 320, 0).unwrap();
        assert!((frame.pts_sec - 11.966667).abs() < 0.001);
        assert_eq!(frame.pixels.len(), 320 * 180 * 4);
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
        let (tx, _rx) = mpsc::channel();
        let ctx = egui::Context::default();
        for fps in [1, 30, 60] {
            let mut gs = GifPlayState::new(
                clips.clone(),
                LoopMode::Once,
                Sampling {
                    fps,
                    speed_pct: 100,
                },
                640,
                360,
            );
            assert!(build_gif_cache(
                &mut session,
                &mut gs,
                &AtomicU64::new(0),
                0,
                &tx,
                &ctx,
                0
            ));
            assert_eq!(gs.cache.len(), fps.max(2) as usize);
            assert_eq!(gs.cache.last().unwrap().clip_index, Some(1));
            if fps == 30 {
                for (i, frame) in gs.cache.iter().enumerate() {
                    let expected = if i < 15 { 2.0 } else { 11.5 } + (i % 15) as f64 / 30.0;
                    assert!((frame.pts_sec - expected).abs() < 0.001);
                }
            }
        }
        for (speed_pct, frames) in [(25, 80), (50, 40), (200, 10)] {
            let mut gs = GifPlayState::new(
                clips.clone(),
                LoopMode::Once,
                Sampling { fps: 20, speed_pct },
                640,
                360,
            );
            assert!(build_gif_cache(
                &mut session,
                &mut gs,
                &AtomicU64::new(0),
                0,
                &tx,
                &ctx,
                0
            ));
            assert_eq!(gs.cache.len(), frames);
            assert_eq!(gs.cache[frames / 2].gif_time_sec, Some(0.5));
            assert_eq!(gs.cache[frames / 2].clip_index, Some(1));
        }
        let engine = VideoEngine::new(ctx);
        engine.open(path);
        engine.play_gif(
            clips,
            LoopMode::Once,
            Sampling {
                fps: 1,
                speed_pct: 100,
            },
            0.0,
        );
        let mut times = Vec::new();
        loop {
            let event = engine.evt_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            match event {
                DecoderEvent::Frame(f) if f.gif_time_sec.is_some() => times.push(Instant::now()),
                DecoderEvent::PlaybackEnded => break,
                DecoderEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
        assert_eq!(times.len(), 2);
        assert!((times[1] - times[0]).as_secs_f64() >= 0.9);
        engine.play_source();
        engine.pause();
        engine.seek(6.5);
        let generation = engine.seek(7.0);
        loop {
            match engine.evt_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                DecoderEvent::Frame(frame) if frame.seek_gen == generation => {
                    assert!((frame.pts_sec - 7.0).abs() < 0.001);
                    assert!(frame.gif_time_sec.is_none());
                    break;
                }
                DecoderEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }
}
