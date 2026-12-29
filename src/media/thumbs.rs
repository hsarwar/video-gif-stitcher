//! On-demand source frames for the timeline filmstrip and its hover preview.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use ffmpeg::util::frame::video::Video as VideoFrame;
use ffmpeg_the_third as ffmpeg;

use super::decoder::OpenSession;
use super::{Notify, frame_pts_sec};

/// Source position in microseconds. Identifies a cached frame.
pub type Key = u64;

pub fn key(sec: f64) -> Key {
    (sec.max(0.0) * 1_000_000.0).round() as Key
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Strip,
    Hover,
}

pub struct Thumb {
    pub kind: Kind,
    pub key: Key,
    pub size: [usize; 2],
    pub pixels: Arc<Vec<u8>>, // tightly packed RGBA
}

#[derive(Default)]
struct Wanted {
    hover: Option<Key>,
    /// Sorted, so neighbouring frames can be decoded without another seek.
    strip: Vec<Key>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    wanted: Mutex<Wanted>,
    cv: Condvar,
}

impl Shared {
    fn closed(&self) -> bool {
        self.wanted.lock().unwrap().closed
    }

    /// Block for the next request. The frame under the pointer goes first.
    fn next(&self) -> Option<(Kind, Key)> {
        let mut w = self.wanted.lock().unwrap();
        loop {
            if w.closed {
                return None;
            }
            if let Some(k) = w.hover.take() {
                return Some((Kind::Hover, k));
            }
            if !w.strip.is_empty() {
                return Some((Kind::Strip, w.strip.remove(0)));
            }
            w = self.cv.wait(w).unwrap();
        }
    }
}

/// One background decoder per open video. Requests replace older ones, so
/// scrolling or zooming quickly never builds up a backlog.
pub struct ThumbWorker {
    shared: Arc<Shared>,
    rx: Receiver<Thumb>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ThumbWorker {
    pub fn new(path: PathBuf, strip_w: u32, hover_w: u32, notify: Notify) -> Self {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel();
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("thumb-worker".into())
            .spawn(move || run(path, [strip_w, hover_w], &worker, &tx, &notify))
            .ok();
        Self { shared, rx, thread }
    }

    pub fn request_strip(&self, keys: Vec<Key>) {
        self.shared.wanted.lock().unwrap().strip = keys;
        self.shared.cv.notify_one();
    }

    pub fn request_hover(&self, key: Key) {
        self.shared.wanted.lock().unwrap().hover = Some(key);
        self.shared.cv.notify_one();
    }

    pub fn drain(&self) -> Vec<Thumb> {
        self.rx.try_iter().collect()
    }
}

impl Drop for ThumbWorker {
    fn drop(&mut self) {
        self.shared.wanted.lock().unwrap().closed = true;
        self.shared.cv.notify_one();
        // FFmpeg crashes if the program exits while a thread still uses it.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    path: PathBuf,
    [strip_w, hover_w]: [u32; 2],
    shared: &Shared,
    tx: &Sender<Thumb>,
    notify: &Notify,
) {
    let Ok(mut s) = OpenSession::open(&path) else {
        return;
    };
    let frame_dur = 1.0 / s.meta.fps.max(1.0);
    let is_gif = s.meta.codec_name.eq_ignore_ascii_case("gif");
    let mut frame = VideoFrame::empty();
    let mut next = VideoFrame::empty();
    let mut pts: Option<f64> = None;

    while let Some((kind, key)) = shared.next() {
        let target = (key as f64 / 1_000_000.0).min(s.meta.duration);
        // Continue forward from nearby frames. Seeking a GIF can restart it, so
        // always decode those in order.
        let ahead =
            pts.is_some_and(|p| target >= p - frame_dur * 0.5 && (is_gif || target - p <= 1.0));
        if !ahead {
            pts = None;
            if s.seek_before(target).is_err() {
                continue;
            }
        }
        // Decode through intervening frames and drain delayed frames at EOF.
        // Keyframe-only decoding can starve buffered H.264 decoders.
        let threshold = target - 0.45 * frame_dur;
        while pts.is_none_or(|t| t < threshold) {
            if shared.closed() {
                return;
            }
            match s.decode_next_raw(&mut next) {
                Ok(true) => {
                    pts = Some(frame_pts_sec(
                        &next,
                        s.meta.time_base,
                        s.meta.start_time_sec,
                    ));
                    std::mem::swap(&mut frame, &mut next);
                }
                Ok(false) => break, // Keep the last valid frame at the end.
                Err(_) => {
                    pts = None;
                    break;
                }
            }
        }
        if pts.is_none() {
            continue;
        }
        let max_w = match kind {
            Kind::Strip => strip_w,
            Kind::Hover => hover_w,
        };
        let Ok((w, h, pixels)) = s.convert_to_rgba(&frame, max_w) else {
            continue;
        };
        let thumb = Thumb {
            kind,
            key,
            size: [w as usize, h as usize],
            pixels,
        };
        if tx.send(thumb).is_err() {
            return;
        }
        notify.call();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a moving 12s 30 fps test pattern"]
    fn samples_distinct_frames_in_any_order() {
        crate::media::init_ffmpeg().unwrap();
        let path = PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        let worker = ThumbWorker::new(path, 160, 480, Notify::new(|| {}));
        let recv = || worker.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        // Coarse, then adjacent frames, then backwards, then the exact end.
        let keys = [0.25, 6.0, 6.0 + 1.0 / 30.0, 6.0 + 2.0 / 30.0, 1.0, 12.0].map(key);
        worker.request_strip(keys.to_vec());
        let mut distinct = std::collections::HashSet::new();
        for k in keys {
            let t = recv();
            assert_eq!((t.kind, t.key), (Kind::Strip, k));
            assert_eq!(t.size, [160, 90]);
            assert_eq!(t.pixels.len(), 160 * 90 * 4);
            distinct.insert(t.pixels);
        }
        assert_eq!(distinct.len(), keys.len());
        worker.request_hover(key(3.0));
        let t = recv();
        assert_eq!((t.kind, t.size), (Kind::Hover, [480, 270]));
    }
}
