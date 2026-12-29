use std::fs::File;
use std::io::BufReader;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::{AnimationDecoder, codecs::gif::GifDecoder};

use super::icons::{self, Icon};
use crate::media::exporter::Draft;
use crate::state::{ExportSettings, LoopMode};

struct Sample {
    image: ColorImage,
    delay: Duration,
    index: u64,
}

// Decode the finished file, including GIF frame disposal, palette changes and
// centisecond delays. A bounded channel keeps a long animation out of RAM.
struct Reader {
    rx: Option<Receiver<Result<Sample, String>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        // Unblock the producer even when playback was paused on a full queue.
        self.rx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn stream(draft: Draft, ctx: egui::Context) -> Reader {
    let (tx, rx) = mpsc::sync_channel(2);
    let worker = std::thread::spawn(move || {
        let read = || -> Result<(), String> {
            loop {
                let input = File::open(&*draft.file).map_err(|e| e.to_string())?;
                let decoder = GifDecoder::new(BufReader::new(input)).map_err(|e| e.to_string())?;
                let mut count = 0;
                for decoded in decoder.into_frames() {
                    let frame = decoded.map_err(|e| e.to_string())?;
                    let (n, d) = frame.delay().numer_denom_ms();
                    let delay = Duration::from_secs_f64(n as f64 / d as f64 / 1000.0);
                    let pixels = frame.into_buffer();
                    let longest = pixels.width().max(pixels.height());
                    let pixels = if longest > 1600 {
                        let scale =
                            |v: u32| ((v as f64 * 1600.0 / longest as f64).round() as u32).max(1);
                        image::imageops::thumbnail(
                            &pixels,
                            scale(pixels.width()),
                            scale(pixels.height()),
                        )
                    } else {
                        pixels
                    };
                    count += 1;
                    let image = ColorImage::from_rgba_unmultiplied(
                        [pixels.width() as usize, pixels.height() as usize],
                        &pixels,
                    );
                    if tx
                        .send(Ok(Sample {
                            image,
                            delay,
                            index: count,
                        }))
                        .is_err()
                    {
                        return Ok(());
                    }
                    ctx.request_repaint();
                }
                if count == 0 {
                    return Err("The GIF contains no frames".into());
                }
                if draft.actual.loop_mode == LoopMode::Once || count == 1 {
                    return Ok(());
                }
            }
        };
        if let Err(message) = read() {
            let _ = tx.send(Err(message));
        }
        drop(tx);
        ctx.request_repaint();
    });
    Reader {
        rx: Some(rx),
        worker: Some(worker),
    }
}

pub(super) struct Review {
    pub draft: Draft,
    pub requested: ExportSettings,
    pub save_error: Option<String>,
    pub saved: Option<std::path::PathBuf>,
    reader: Reader,
    texture: Option<TextureHandle>,
    due: Instant,
    delay_left: Duration,
    paused: bool,
    ended: bool,
    frame: u64,
    error: Option<String>,
}

impl Review {
    pub fn new(draft: Draft, ctx: &egui::Context, requested: ExportSettings) -> Self {
        let reader = stream(draft.clone(), ctx.clone());
        Self {
            draft,
            requested,
            reader,
            texture: None,
            due: Instant::now(),
            delay_left: Duration::ZERO,
            paused: false,
            ended: false,
            frame: 0,
            error: None,
            save_error: None,
            saved: None,
        }
    }

    fn advance(&mut self, ctx: &egui::Context) {
        if self.ended || self.paused {
            return;
        }
        let now = Instant::now();
        if self.due <= now {
            match self.reader.rx.as_ref().unwrap().try_recv() {
                Ok(sample) => match sample {
                    Ok(sample) => {
                        if let Some(texture) = self.texture.as_mut() {
                            texture.set(sample.image, TextureOptions::LINEAR);
                        } else {
                            self.texture = Some(ctx.load_texture(
                                "encoded_gif",
                                sample.image,
                                TextureOptions::LINEAR,
                            ));
                        }
                        if self.frame == 0
                            || now.duration_since(self.due) > Duration::from_millis(100)
                        {
                            self.due = now;
                        }
                        self.frame = sample.index;
                        self.due += sample.delay;
                    }
                    Err(e) => {
                        self.ended = true;
                        self.error = Some(e);
                    }
                },
                Err(TryRecvError::Disconnected) => self.ended = true,
                Err(TryRecvError::Empty) => return,
            }
        }
        if !self.ended {
            ctx.request_repaint_after(self.due.saturating_duration_since(Instant::now()));
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, dimensions: (u32, u32), height: f32) {
        let ctx = ui.ctx().clone();
        self.advance(&ctx);
        let (w, h) = dimensions;
        let size = egui::vec2(ui.available_width(), height);
        let (rect, area) = ui.allocate_exact_size(size, egui::Sense::click());
        ui.painter()
            .rect_filled(rect, 5.0, ui.visuals().extreme_bg_color);
        if let Some(tex) = &self.texture {
            let scale = (size.x / w as f32).min(size.y / h as f32).min(1.0);
            let bounds =
                egui::Rect::from_center_size(rect.center(), egui::vec2(w as f32, h as f32) * scale);
            ui.painter().image(
                tex.id(),
                bounds,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else if self.error.is_none() {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Loading GIF…",
                egui::FontId::proportional(14.0),
                ui.visuals().text_color(),
            );
        }
        if let Some(error) = &self.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Preview failed. {error}"),
            );
        }
        ui.horizontal(|ui| {
            let stopped = self.paused || self.ended;
            let toggle = icons::button(
                ui,
                self.texture.is_some(),
                if stopped { Icon::Play } else { Icon::Pause },
                if stopped { "Play GIF" } else { "Pause GIF" },
            );
            let restart = icons::button(ui, true, Icon::Restart, "Replay from start").clicked();
            let pressed =
                area.clicked() || toggle.clicked() || ui.input(|i| i.key_pressed(egui::Key::Space));
            if restart || (pressed && self.ended) {
                self.reader = stream(self.draft.clone(), ctx.clone());
                self.due = Instant::now();
                self.paused = false;
                self.ended = false;
                self.error = None;
                self.frame = 0;
            } else if pressed {
                self.paused = !self.paused;
                if self.paused {
                    self.delay_left = self.due.saturating_duration_since(Instant::now());
                } else {
                    self.due = Instant::now() + self.delay_left;
                    ctx.request_repaint();
                }
            }
            ui.monospace(format!("Frame {} / {}", self.frame, self.draft.frames));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.strong(if self.draft.bytes < 100_000 {
                    format!("GIF size  {:.1} KB", self.draft.bytes as f64 / 1000.0)
                } else {
                    format!("GIF size  {:.2} MB", self.draft.bytes as f64 / 1_000_000.0)
                })
                .on_hover_text(format!("{} bytes", self.draft.bytes));
            });
        });
        let s = self.draft.actual;
        ui.label(format!(
            "{w}×{h}   ·   {} fps   ·   {:.2}s   ·   {}×   ·   {}   ·   {}{}",
            s.fps,
            self.draft.frames as f64 / s.fps as f64,
            s.speed(),
            s.quality.label(),
            s.loop_mode.label(),
            if self.requested != s {
                "   ·   Adjusted to fit size limit"
            } else {
                ""
            }
        ));

        if let Some(e) = &self.save_error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if let Some(p) = &self.saved {
            ui.horizontal(|ui| {
                if let Some(dir) = p.parent()
                    && ui.button("Open folder").clicked()
                {
                    super::save::open_folder(dir);
                }
                ui.add(egui::Label::new(format!("Saved to {}", p.display())).truncate())
                    .on_hover_text(p.display().to_string());
            });
        }
    }
}
