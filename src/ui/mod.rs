mod sidebar;
mod timeline;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Layout, Margin,
    Panel, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2,
};

use crate::media::decoder::{DecoderEvent, VideoEngine};
use crate::media::exporter::{ExportEvent, ExportJob};
use crate::media::{VideoMeta, init_ffmpeg};
use crate::state::{
    ACCENT, ACCENT_HOVER, AMBER, AMBER_SOFT_TEXT, BG_APP, BG_ELEVATED, BG_INPUT, BG_PANEL, BORDER,
    BORDER_SUBTLE, CLIP_COLORS, Clip, ClipRange, ERROR_RED, ExportSettings, PreviewMode,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, find_clip_at_time, fmt_time, map_gif_time_to_source,
    total_clip_duration, with_alpha,
};

const THUMB_SLOTS: usize = 24;

pub struct ExportModalState {
    pub open: bool,
    pub fraction: f32,
    pub status: String,
    pub summary: String,
    pub done: bool,
    pub failed: bool,
    pub cancelled: bool,
    pub file_bytes: u64,
    pub frame_count: u64,
}

pub struct StitcherApp {
    engine: VideoEngine,
    meta: Option<VideoMeta>,
    preview_tex: Option<TextureHandle>,
    preview_size: [usize; 2],
    thumbnails: Vec<Option<TextureHandle>>,

    current_time: f64,
    gif_time: f64,
    playing: bool,
    mode: PreviewMode,

    clips: Vec<Clip>,
    next_clip_id: u64,
    selected_clip_id: Option<u64>,
    pending_in: Option<f64>,

    settings: ExportSettings,

    // Manual add range form state
    add_start_text: String,
    add_end_text: String,
    form_msg: String,

    // Inline clip edit buffers keyed by clip id
    edit_buffers: std::collections::HashMap<u64, (String, String)>,

    // Drag-to-reorder state
    dragging_clip_id: Option<u64>,

    // Timeline state
    zoom: f32,
    trimming: Option<(u64, bool)>, // (clip_id, is_start_edge)
    scrubbing: bool,

    // Export state
    export_job: Option<ExportJob>,
    export_modal: Option<ExportModalState>,

    // Toast
    toast: Option<(String, Instant)>,
    fatal_error: Option<String>,
}

impl StitcherApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_dark_theme(&cc.egui_ctx);
        let fatal_error = init_ffmpeg().err();
        let engine = VideoEngine::new(cc.egui_ctx.clone());
        let thumbnails = (0..THUMB_SLOTS).map(|_| None).collect();

        Self {
            engine,
            meta: None,
            preview_tex: None,
            preview_size: [0, 0],
            thumbnails,
            current_time: 0.0,
            gif_time: 0.0,
            playing: false,
            mode: PreviewMode::Source,
            clips: Vec::new(),
            next_clip_id: 1,
            selected_clip_id: None,
            pending_in: None,
            settings: ExportSettings::default(),
            add_start_text: String::new(),
            add_end_text: String::new(),
            form_msg: String::new(),
            edit_buffers: std::collections::HashMap::new(),
            dragging_clip_id: None,
            zoom: 1.0,
            trimming: None,
            scrubbing: false,
            export_job: None,
            export_modal: None,
            toast: None,
            fatal_error,
        }
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(2)));
    }

    pub fn open_video_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Select Video File")
            .add_filter(
                "Video files",
                &[
                    "mp4", "mkv", "mov", "webm", "avi", "m4v", "wmv", "flv", "ts", "mts", "mpg",
                    "mpeg",
                ],
            )
            .add_filter("All files", &["*"])
            .pick_file()
        {
            self.load_video(path);
        }
    }

    pub fn load_video(&mut self, path: PathBuf) {
        self.playing = false;
        self.mode = PreviewMode::Source;
        self.pending_in = None;
        self.current_time = 0.0;
        self.gif_time = 0.0;
        self.zoom = 1.0;
        self.clips.clear();
        self.edit_buffers.clear();
        self.selected_clip_id = None;
        self.form_msg.clear();
        self.thumbnails = (0..THUMB_SLOTS).map(|_| None).collect();
        self.preview_tex = None;
        self.engine.open(path.clone());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "video".into());
        self.show_toast(format!("Opening {name}..."));
    }

    fn sync_gif_settings_to_engine(&self) {
        if self.mode == PreviewMode::Gif {
            let ranges = self.clip_ranges();
            self.engine
                .update_gif_settings(ranges, self.settings.loop_mode, self.settings.fps);
        }
    }

    pub fn clip_ranges(&self) -> Vec<ClipRange> {
        self.clips.iter().map(ClipRange::from_clip).collect()
    }

    pub fn add_clip(&mut self, start: f64, end: f64) -> bool {
        let Some(meta) = self.meta.as_ref() else {
            self.show_toast("Open a video first");
            return false;
        };
        let dur = meta.duration.max(0.0);
        let s = (start.max(0.0) * 10.0).round() / 10.0;
        let e = (end.min(dur) * 10.0).round() / 10.0;
        if e - s < 0.2 {
            self.show_toast("Clip must be at least 0.2s long");
            return false;
        }
        let color = CLIP_COLORS[((self.next_clip_id - 1) as usize) % CLIP_COLORS.len()];
        let clip = Clip {
            id: self.next_clip_id,
            start: s,
            end: e,
            color,
        };
        self.next_clip_id += 1;
        self.selected_clip_id = Some(clip.id);
        self.edit_buffers
            .insert(clip.id, (format!("{s:.1}s"), format!("{e:.1}s")));
        self.clips.push(clip);
        self.jump_to_time(s);
        self.sync_gif_settings_to_engine();
        self.show_toast(format!("Added Clip {} ({s:.1}–{e:.1}s)", self.clips.len()));
        true
    }

    pub fn remove_clip(&mut self, id: u64) {
        self.clips.retain(|c| c.id != id);
        self.edit_buffers.remove(&id);
        if self.selected_clip_id == Some(id) {
            self.selected_clip_id = self.clips.first().map(|c| c.id);
        }
        let total = total_clip_duration(&self.clips);
        if self.gif_time > total {
            self.gif_time = 0.0;
        }
        if self.clips.is_empty() && self.mode == PreviewMode::Gif {
            self.playing = false;
            self.engine.pause();
        }
        self.sync_gif_settings_to_engine();
    }

    pub fn jump_to_clip(&mut self, clip_id: u64) {
        let Some((idx, clip)) = self
            .clips
            .iter()
            .enumerate()
            .find(|(_, c)| c.id == clip_id)
            .map(|(i, c)| (i, c.clone()))
        else {
            return;
        };
        self.selected_clip_id = Some(clip_id);
        if self.mode == PreviewMode::Gif {
            let mut acc = 0.0;
            for (i, c) in self.clips.iter().enumerate() {
                if i == idx {
                    break;
                }
                acc += c.duration();
            }
            self.gif_time = acc;
            if self.playing {
                self.engine.play_gif(
                    self.clip_ranges(),
                    self.settings.loop_mode,
                    self.settings.fps,
                    self.gif_time,
                );
            } else {
                self.current_time = clip.start;
                self.engine.seek(clip.start);
            }
        } else {
            self.jump_to_time(clip.start);
        }
    }

    pub fn jump_to_time(&mut self, sec: f64) {
        let max_t = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let clamped = sec.clamp(0.0, max_t.max(0.0));
        self.current_time = clamped;
        if self.meta.is_some() {
            self.engine.seek(clamped);
        }
    }

    pub fn set_mode(&mut self, mode: PreviewMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        if mode == PreviewMode::Gif {
            self.gif_time = 0.0;
            if !self.clips.is_empty() && self.meta.is_some() {
                self.playing = true;
                self.engine.play_gif(
                    self.clip_ranges(),
                    self.settings.loop_mode,
                    self.settings.fps,
                    0.0,
                );
            } else {
                self.playing = false;
                self.engine.pause();
                self.show_toast("Add at least one clip to preview the GIF");
            }
        } else {
            self.playing = false;
            self.engine.pause();
            if self.meta.is_some() {
                self.engine.seek(self.current_time);
            }
        }
    }

    pub fn toggle_play(&mut self) {
        if self.meta.is_none() {
            self.open_video_dialog();
            return;
        }
        if self.playing {
            self.playing = false;
            self.engine.pause();
        } else if self.mode == PreviewMode::Gif {
            if self.clips.is_empty() {
                self.show_toast("Add at least one clip to preview the GIF");
                return;
            }
            let total = total_clip_duration(&self.clips);
            if self.gif_time >= total - 0.05 {
                self.gif_time = 0.0;
            }
            self.playing = true;
            self.engine.play_gif(
                self.clip_ranges(),
                self.settings.loop_mode,
                self.settings.fps,
                self.gif_time,
            );
        } else {
            self.playing = true;
            self.engine.play_source();
        }
    }

    pub fn mark_in(&mut self) {
        if self.meta.is_none() {
            return;
        }
        if self.mode == PreviewMode::Gif {
            self.set_mode(PreviewMode::Source);
        }
        let t = (self.current_time * 10.0).round() / 10.0;
        self.pending_in = Some(t);
        self.show_toast(format!("Start marked at {} — scrub & press O", fmt_time(t)));
    }

    pub fn mark_out(&mut self) {
        let Some(a) = self.pending_in else {
            self.show_toast("Mark a start point (I) first");
            return;
        };
        let b = self.current_time;
        self.pending_in = None;
        self.add_clip(a.min(b), a.max(b));
    }

    pub fn start_export(&mut self, ctx: &egui::Context) {
        let Some(meta) = self.meta.as_ref() else {
            return;
        };
        if self.clips.is_empty() {
            return;
        }
        let stem = meta
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "output".into());
        let default_name = format!("{stem}_clips.gif");
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save Stitched GIF")
            .add_filter("GIF Image", &["gif"])
            .set_file_name(&default_name);
        if let Some(parent) = meta.path.parent() {
            dialog = dialog.set_directory(parent);
        }
        let Some(out_path) = dialog.save_file() else {
            return;
        };

        // Pause playback during export so CPU focuses 100% on encoding.
        if self.playing {
            self.playing = false;
            self.engine.pause();
        }

        let (w, h) = self.settings.resolved_dims(meta.width, meta.height);
        let total = total_clip_duration(&self.clips);
        let cuts_desc = self
            .clips
            .iter()
            .enumerate()
            .map(|(i, c)| format!("#{} ({:.1}–{:.1}s)", i + 1, c.start, c.end))
            .collect::<Vec<_>>()
            .join(", ");
        let summary = format!(
            "Output: {}\nCuts: {}\nFormat: {}×{} · {} fps · {:.1}s · {} · {}",
            out_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| out_path.display().to_string()),
            cuts_desc,
            w,
            h,
            self.settings.fps,
            total,
            self.settings.loop_mode.label(),
            self.settings.quality.label()
        );

        self.export_modal = Some(ExportModalState {
            open: true,
            fraction: 0.0,
            status: "Starting in-process FFmpeg export...".into(),
            summary,
            done: false,
            failed: false,
            cancelled: false,
            file_bytes: 0,
            frame_count: 0,
        });

        self.export_job = Some(ExportJob::start(
            meta.path.clone(),
            out_path,
            self.clip_ranges(),
            self.settings,
            ctx.clone(),
        ));
    }

    fn pump_events(&mut self, ctx: &egui::Context) {
        for evt in self.engine.drain_events() {
            match evt {
                DecoderEvent::Opened(meta) => {
                    self.meta = Some(meta);
                }
                DecoderEvent::Frame(frame) => {
                    self.current_time = frame.pts_sec;
                    if let Some(gt) = frame.gif_time_sec {
                        self.gif_time = gt;
                    }
                    let size = [frame.width as usize, frame.height as usize];
                    let img = ColorImage::from_rgba_unmultiplied(size, &frame.pixels);
                    if let Some(tex) = self.preview_tex.as_mut() {
                        if self.preview_size == size {
                            tex.set(img, TextureOptions::LINEAR);
                        } else {
                            *tex = ctx.load_texture("preview", img, TextureOptions::LINEAR);
                            self.preview_size = size;
                        }
                    } else {
                        self.preview_tex =
                            Some(ctx.load_texture("preview", img, TextureOptions::LINEAR));
                        self.preview_size = size;
                    }
                }
                DecoderEvent::Thumbnail(t) => {
                    if t.index < self.thumbnails.len() {
                        let img = ColorImage::from_rgba_unmultiplied(
                            [t.width as usize, t.height as usize],
                            &t.pixels,
                        );
                        self.thumbnails[t.index] = Some(ctx.load_texture(
                            format!("thumb_{}", t.index),
                            img,
                            TextureOptions::LINEAR,
                        ));
                    }
                }
                DecoderEvent::PlaybackEnded => {
                    self.playing = false;
                }
                DecoderEvent::Error(e) => {
                    self.show_toast(e);
                }
            }
        }

        if let Some(job) = self.export_job.as_ref() {
            let events = job.drain();
            let mut finished = false;
            for evt in events {
                if let Some(modal) = self.export_modal.as_mut() {
                    match evt {
                        ExportEvent::Progress { fraction, status } => {
                            modal.fraction = fraction;
                            modal.status = status;
                        }
                        ExportEvent::Done {
                            output_path,
                            file_bytes,
                            frame_count,
                        } => {
                            modal.fraction = 1.0;
                            modal.done = true;
                            modal.file_bytes = file_bytes;
                            modal.frame_count = frame_count;
                            let mb = file_bytes as f64 / (1024.0 * 1024.0);
                            modal.status = format!(
                                "Saved {} ({mb:.2} MB, {frame_count} frames)",
                                output_path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            );
                            finished = true;
                        }
                        ExportEvent::Cancelled => {
                            modal.cancelled = true;
                            modal.done = true;
                            modal.status = "Export cancelled.".into();
                            finished = true;
                        }
                        ExportEvent::Error(e) => {
                            modal.failed = true;
                            modal.done = true;
                            modal.status = format!("Export failed: {e}");
                            finished = true;
                        }
                    }
                }
            }
            if finished {
                self.export_job = None;
            }
        }
    }

    fn handle_shortcuts_and_drops(&mut self, ctx: &egui::Context) {
        // Explorer drag-and-drop
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if let Some(path) = dropped.into_iter().next() {
            self.load_video(path);
        }

        // Ignore shortcuts while typing in text inputs.
        if ctx.egui_wants_keyboard_input() || self.export_modal.is_some() {
            return;
        }

        let (space, key_i, key_o, left, right) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::I),
                i.key_pressed(egui::Key::O),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
            )
        });

        if space {
            self.toggle_play();
        } else if key_i {
            self.mark_in();
        } else if key_o {
            self.mark_out();
        } else if left && self.meta.is_some() {
            self.playing = false;
            self.engine.pause();
            if self.mode == PreviewMode::Gif {
                self.gif_time = (self.gif_time - 1.0 / self.settings.fps.max(1) as f64).max(0.0);
                if let Some((_, _, src)) = map_gif_time_to_source(&self.clips, self.gif_time) {
                    self.jump_to_time(src);
                }
            } else {
                self.engine.step_frame(-1);
            }
        } else if right && self.meta.is_some() {
            self.playing = false;
            self.engine.pause();
            if self.mode == PreviewMode::Gif {
                let total = total_clip_duration(&self.clips);
                self.gif_time =
                    (self.gif_time + 1.0 / self.settings.fps.max(1) as f64).min(total);
                if let Some((_, _, src)) = map_gif_time_to_source(&self.clips, self.gif_time) {
                    self.jump_to_time(src);
                }
            } else {
                self.engine.step_frame(1);
            }
        }
    }

    fn render_topbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let total_gif = total_clip_duration(&self.clips);
        Panel::top("topbar")
            .exact_size(56.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 0))
                    .outer_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 10,
                        bottom: 5,
                    }),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    // Brand logo tile
                    let (logo_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                    ui.painter()
                        .rect_filled(logo_rect, CornerRadius::same(8), ACCENT);
                    let stroke = Stroke::new(2.0, BG_APP);
                    let c = logo_rect.center();
                    ui.painter().rect_stroke(
                        Rect::from_center_size(c + Vec2::new(-6.0, 0.0), Vec2::new(7.0, 12.0)),
                        CornerRadius::same(2),
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().rect_stroke(
                        Rect::from_center_size(c + Vec2::new(6.0, 0.0), Vec2::new(7.0, 12.0)),
                        CornerRadius::same(2),
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                    ui.painter()
                        .line_segment([c + Vec2::new(-2.5, 0.0), c + Vec2::new(2.5, 0.0)], stroke);

                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("video-gif-stitcher")
                            .size(14.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    Frame::new()
                        .fill(with_alpha(AMBER, 28))
                        .stroke(Stroke::new(1.0, with_alpha(AMBER, 85)))
                        .corner_radius(CornerRadius::same(255))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("NATIVE · FFMPEG 8.1")
                                    .size(9.5)
                                    .strong()
                                    .color(AMBER),
                            );
                        });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let export_enabled = self.meta.is_some()
                            && !self.clips.is_empty()
                            && self.export_job.is_none();
                        let export_btn = egui::Button::new(
                            RichText::new(format!("Export GIF ({total_gif:.1}s)"))
                                .color(Color32::WHITE)
                                .strong()
                                .size(12.5),
                        )
                        .fill(if export_enabled {
                            ACCENT
                        } else {
                            with_alpha(ACCENT, 100)
                        })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(140.0, 32.0));
                        if ui.add_enabled(export_enabled, export_btn).clicked() {
                            self.start_export(ctx);
                        }

                        let select_btn = egui::Button::new(
                            RichText::new("Select Video").color(TEXT_PRIMARY).size(12.5),
                        )
                        .fill(BG_ELEVATED)
                        .stroke(Stroke::new(1.0, BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(108.0, 32.0));
                        if ui.add(select_btn).clicked() {
                            self.open_video_dialog();
                        }

                        // File pill in remaining middle space
                        if let Some(meta) = self.meta.as_ref() {
                            ui.add_space(12.0);
                            Frame::new()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(255))
                                .inner_margin(Margin::symmetric(12, 5))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(&meta.file_name)
                                                .size(12.0)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                        ui.label(
                                            RichText::new(meta.display_meta())
                                                .monospace()
                                                .size(11.0)
                                                .color(TEXT_MUTED),
                                        );
                                    });
                                });
                        }
                    });
                });
            });
    }

    fn render_stage(&mut self, ui: &mut egui::Ui) {
        let total_gif = total_clip_duration(&self.clips);
        let duration = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);

        let active_match = if self.mode == PreviewMode::Gif {
            map_gif_time_to_source(&self.clips, self.gif_time).map(|(i, c, _)| (i, c.clone()))
        } else {
            find_clip_at_time(&self.clips, self.current_time).map(|(i, c)| (i, c.clone()))
        };

        Frame::new()
            .fill(BG_PANEL)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(10))
            .show(ui, |ui| {
                // Stage header
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            // Mode switch
                            Frame::new()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0, BORDER))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(2))
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    for (m, label) in [
                                        (PreviewMode::Source, "Source Video"),
                                        (PreviewMode::Gif, "Stitched GIF Preview"),
                                    ] {
                                        let active = self.mode == m;
                                        let btn = egui::Button::new(
                                            RichText::new(label)
                                                .size(11.5)
                                                .color(if active {
                                                    TEXT_PRIMARY
                                                } else {
                                                    TEXT_SECONDARY
                                                }),
                                        )
                                        .fill(if active {
                                            BG_ELEVATED
                                        } else {
                                            Color32::TRANSPARENT
                                        })
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(4));
                                        if ui.add(btn).clicked() {
                                            self.set_mode(m);
                                        }
                                    }
                                });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let (dot_col, bg_col, border_col, text) =
                                    if let Some((idx, ref clip)) = active_match {
                                        (
                                            clip.color,
                                            with_alpha(clip.color, 36),
                                            with_alpha(clip.color, 140),
                                            format!(
                                                "Inside Clip {} · {} – {}",
                                                idx + 1,
                                                fmt_time(clip.start),
                                                fmt_time(clip.end)
                                            ),
                                        )
                                    } else {
                                        (
                                            TEXT_MUTED,
                                            BG_INPUT,
                                            BORDER_SUBTLE,
                                            if self.mode == PreviewMode::Gif {
                                                "No clips marked".into()
                                            } else {
                                                "Outside marked clips".into()
                                            },
                                        )
                                    };
                                Frame::new()
                                    .fill(bg_col)
                                    .stroke(Stroke::new(1.0, border_col))
                                    .corner_radius(CornerRadius::same(255))
                                    .inner_margin(Margin::symmetric(10, 3))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let (r, _) = ui.allocate_exact_size(
                                                Vec2::splat(7.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().circle_filled(r.center(), 3.5, dot_col);
                                            ui.label(
                                                RichText::new(text)
                                                    .size(11.5)
                                                    .color(TEXT_PRIMARY),
                                            );
                                        });
                                    });
                            });
                        });
                    });

                // Subtle header separator
                let sep_rect = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [sep_rect.left_top(), sep_rect.right_top()],
                    Stroke::new(1.0, BORDER_SUBTLE),
                );

                // Preview area (reserves 48px at bottom for transport bar)
                let avail = ui.available_size();
                let preview_h = (avail.y - 50.0).max(160.0);
                let (area_rect, area_resp) =
                    ui.allocate_exact_size(Vec2::new(avail.x, preview_h), Sense::click());
                ui.painter()
                    .rect_filled(area_rect, CornerRadius::ZERO, Color32::from_rgb(0x0b, 0x0d, 0x12));

                let aspect = if let Some(meta) = self.meta.as_ref() {
                    if meta.width > 0 && meta.height > 0 {
                        meta.width as f32 / meta.height as f32
                    } else {
                        16.0 / 9.0
                    }
                } else {
                    16.0 / 9.0
                };

                let pad = Vec2::new(22.0, 14.0);
                let max_box = (area_rect.size() - pad * 2.0).max(Vec2::splat(64.0));
                let frame_size = if max_box.x / max_box.y > aspect {
                    Vec2::new(max_box.y * aspect, max_box.y)
                } else {
                    Vec2::new(max_box.x, max_box.x / aspect)
                };
                let frame_rect = Rect::from_center_size(area_rect.center(), frame_size);

                // Click video frame to toggle play/open
                if area_resp.clicked() {
                    if self.meta.is_some() {
                        self.toggle_play();
                    } else {
                        self.open_video_dialog();
                    }
                }

                // Draw video frame or empty drop zone
                let frame_border_col = if let Some((_, ref clip)) = active_match {
                    with_alpha(clip.color, 180)
                } else {
                    Color32::from_rgb(0x2c, 0x33, 0x45)
                };
                ui.painter()
                    .rect_filled(frame_rect, CornerRadius::same(10), Color32::from_rgb(0x10, 0x15, 0x21));

                if let Some(tex) = self.preview_tex.as_ref() {
                    ui.painter().image(
                        tex.id(),
                        frame_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );

                    // Top overlay chips
                    let top_left_text = if let Some((idx, ref clip)) = active_match {
                        format!("CLIP {} · {:.1}s – {:.1}s", idx + 1, clip.start, clip.end)
                    } else if self.mode == PreviewMode::Gif {
                        "GIF PREVIEW EMPTY".into()
                    } else {
                        "SOURCE VIDEO".into()
                    };
                    draw_overlay_chip(
                        ui.painter(),
                        frame_rect.left_top() + Vec2::new(10.0, 10.0),
                        &top_left_text,
                        false,
                    );
                    let top_right_text = if self.mode == PreviewMode::Gif && total_gif > 0.0 {
                        format!("{} / {} GIF", fmt_time(self.gif_time), fmt_time(total_gif))
                    } else {
                        format!("{} / {}", fmt_time(self.current_time), fmt_time(duration))
                    };
                    draw_overlay_chip(
                        ui.painter(),
                        frame_rect.right_top() + Vec2::new(-10.0, 10.0),
                        &top_right_text,
                        true,
                    );

                    // Loop chip in GIF mode
                    if self.mode == PreviewMode::Gif {
                        let loop_text = format!("Loop: {}", self.settings.loop_mode.label());
                        draw_overlay_chip(
                            ui.painter(),
                            frame_rect.right_bottom() + Vec2::new(-10.0, -30.0),
                            &loop_text,
                            true,
                        );
                        // Bottom progress bar
                        let pct = if total_gif > 0.0 {
                            (self.gif_time / total_gif).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        let bar_bg = Rect::from_min_max(
                            Pos2::new(frame_rect.left(), frame_rect.bottom() - 3.0),
                            frame_rect.right_bottom(),
                        );
                        ui.painter()
                            .rect_filled(bar_bg, CornerRadius::ZERO, with_alpha(Color32::WHITE, 30));
                        let bar_fill = Rect::from_min_max(
                            bar_bg.left_top(),
                            Pos2::new(bar_bg.left() + bar_bg.width() * pct, bar_bg.bottom()),
                        );
                        ui.painter()
                            .rect_filled(bar_fill, CornerRadius::ZERO, ACCENT);
                    }

                    // Center play badge when paused
                    if !self.playing {
                        let c = frame_rect.center();
                        ui.painter()
                            .circle_filled(c, 26.0, Color32::from_rgba_unmultiplied(10, 12, 17, 165));
                        ui.painter().circle_stroke(
                            c,
                            26.0,
                            Stroke::new(1.0, with_alpha(Color32::WHITE, 60)),
                        );
                        let tri = vec![
                            c + Vec2::new(-6.0, -9.0),
                            c + Vec2::new(-6.0, 9.0),
                            c + Vec2::new(10.0, 0.0),
                        ];
                        ui.painter()
                            .add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
                    }
                } else {
                    // Empty state prompt
                    let c = frame_rect.center();
                    ui.painter().text(
                        c + Vec2::new(0.0, -14.0),
                        Align2::CENTER_CENTER,
                        "Drop a video here or click Select Video",
                        FontId::proportional(17.0),
                        TEXT_PRIMARY,
                    );
                    ui.painter().text(
                        c + Vec2::new(0.0, 14.0),
                        Align2::CENTER_CENTER,
                        "MP4 · MKV · MOV · WebM · AVI · HEVC — opens instantly in FFmpeg 8.1",
                        FontId::proportional(12.0),
                        TEXT_MUTED,
                    );
                }

                ui.painter().rect_stroke(
                    frame_rect,
                    CornerRadius::same(10),
                    Stroke::new(
                        if active_match.is_some() { 2.0 } else { 1.0 },
                        frame_border_col,
                    ),
                    egui::StrokeKind::Inside,
                );

                // Transport bar separator
                let tsep = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [tsep.left_top(), tsep.right_top()],
                    Stroke::new(1.0, BORDER_SUBTLE),
                );

                // Transport bar
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let has_video = self.meta.is_some();
                            if small_btn(ui, "◀|", has_video).on_hover_text("Previous frame (←)").clicked() {
                                self.playing = false;
                                self.engine.pause();
                                self.engine.step_frame(-1);
                            }
                            let play_label = if self.playing { "Pause" } else { "Play" };
                            if small_btn(ui, play_label, has_video).on_hover_text("Play / Pause (Space)").clicked() {
                                self.toggle_play();
                            }
                            if small_btn(ui, "|▶", has_video).on_hover_text("Next frame (→)").clicked() {
                                self.playing = false;
                                self.engine.pause();
                                self.engine.step_frame(1);
                            }

                            let timecode = if self.mode == PreviewMode::Gif && total_gif > 0.0 {
                                format!("{} / {} GIF", fmt_time(self.gif_time), fmt_time(total_gif))
                            } else {
                                format!("{} / {}", fmt_time(self.current_time), fmt_time(duration))
                            };
                            Frame::new()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(10, 5))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(timecode)
                                            .monospace()
                                            .size(12.0)
                                            .color(TEXT_PRIMARY),
                                    );
                                });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let add3 = egui::Button::new(
                                    RichText::new("+ Add 3s Clip")
                                        .size(12.0)
                                        .color(Color32::from_rgb(0xff, 0xb1, 0x9e)),
                                )
                                .fill(BG_ELEVATED)
                                .stroke(Stroke::new(1.0, with_alpha(ACCENT, 120)))
                                .corner_radius(CornerRadius::same(6));
                                if ui.add_enabled(has_video, add3).clicked() {
                                    let s = self.current_time;
                                    self.add_clip(s, s + 3.0);
                                }

                                if small_btn(ui, "Mark End [O]", has_video && self.pending_in.is_some())
                                    .clicked()
                                {
                                    self.mark_out();
                                }

                                let mark_in_btn = egui::Button::new(
                                    RichText::new("Mark Start [I]").size(12.0).color(
                                        if self.pending_in.is_some() {
                                            AMBER_SOFT_TEXT
                                        } else {
                                            TEXT_PRIMARY
                                        },
                                    ),
                                )
                                .fill(if self.pending_in.is_some() {
                                    with_alpha(AMBER, 36)
                                } else {
                                    BG_ELEVATED
                                })
                                .stroke(Stroke::new(
                                    1.0,
                                    if self.pending_in.is_some() {
                                        with_alpha(AMBER, 165)
                                    } else {
                                        BORDER
                                    },
                                ))
                                .corner_radius(CornerRadius::same(6));
                                if ui.add_enabled(has_video, mark_in_btn).clicked() {
                                    self.mark_in();
                                }

                                if let Some(in_t) = self.pending_in {
                                    Frame::new()
                                        .fill(with_alpha(AMBER, 26))
                                        .stroke(Stroke::new(1.0, with_alpha(AMBER, 75)))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(8, 4))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(format!("IN {}", fmt_time(in_t)))
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(AMBER_SOFT_TEXT),
                                            );
                                        });
                                }
                            });
                        });
                    });
            });
    }

    fn render_export_modal(&mut self, ctx: &egui::Context) {
        let mut close = false;
        let mut cancel = false;
        let mut open_preview = false;

        if let Some(modal) = self.export_modal.as_ref() {
            if modal.open {
                egui::Window::new(if modal.done {
                    if modal.failed {
                        "Export Failed"
                    } else if modal.cancelled {
                        "Export Cancelled"
                    } else {
                        "Export Complete"
                    }
                } else {
                    "Exporting GIF..."
                })
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(430.0, 210.0))
                .frame(
                    Frame::new()
                        .fill(BG_PANEL)
                        .stroke(Stroke::new(1.0, BORDER))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::same(18)),
                )
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(&modal.status)
                            .size(12.5)
                            .color(if modal.failed {
                                ERROR_RED
                            } else {
                                TEXT_SECONDARY
                            }),
                    );
                    ui.add_space(10.0);

                    let bar = egui::ProgressBar::new(modal.fraction)
                        .fill(ACCENT)
                        .desired_height(10.0)
                        .show_percentage();
                    ui.add(bar);
                    ui.add_space(10.0);

                    Frame::new()
                        .fill(BG_INPUT)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(&modal.summary)
                                    .monospace()
                                    .size(11.0)
                                    .color(TEXT_SECONDARY),
                            );
                        });
                    ui.add_space(12.0);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if modal.done {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Done").color(Color32::WHITE).strong(),
                                    )
                                    .fill(ACCENT)
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(76.0, 28.0)),
                                )
                                .clicked()
                            {
                                close = true;
                            }
                            if !modal.failed && !modal.cancelled {
                                if small_btn(ui, "Preview Stitched GIF", true).clicked() {
                                    close = true;
                                    open_preview = true;
                                }
                            }
                        } else if small_btn(ui, "Cancel", true).clicked() {
                            cancel = true;
                        }
                    });
                });
            }
        }

        if cancel {
            if let Some(job) = self.export_job.as_ref() {
                job.cancel();
            }
        }
        if close {
            self.export_modal = None;
        }
        if open_preview {
            self.set_mode(PreviewMode::Gif);
        }
    }

    fn render_toast(&mut self, ctx: &egui::Context) {
        let Some((msg, until)) = self.toast.clone() else {
            return;
        };
        if Instant::now() >= until {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(200));
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -24.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(0x1f, 0x24, 0x32))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x39, 0x42, 0x5a)))
                    .corner_radius(CornerRadius::same(255))
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.label(RichText::new(msg).size(12.0).color(TEXT_PRIMARY));
                    });
            });
    }
}

impl eframe::App for StitcherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.pump_events(&ctx);
        self.handle_shortcuts_and_drops(&ctx);

        // Background fill
        let screen = ui.max_rect();
        ui.painter().rect_filled(screen, CornerRadius::ZERO, BG_APP);

        if let Some(err) = self.fatal_error.clone() {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new(err).color(ERROR_RED).size(15.0));
                });
            });
            return;
        }

        // Top bar
        self.render_topbar(ui, &ctx);

        // Bottom timeline panel
        self.render_timeline(ui);

        // Right sidebar
        self.render_sidebar(ui);

        // Center preview stage
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_APP).inner_margin(Margin {
                left: 10,
                right: 5,
                top: 5,
                bottom: 5,
            }))
            .show(ui, |ui| {
                self.render_stage(ui);
            });

        self.render_export_modal(&ctx);
        self.render_toast(&ctx);
    }
}

pub fn small_btn(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.0).color(TEXT_PRIMARY))
        .fill(BG_ELEVATED)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(6));
    ui.add_enabled(enabled, btn)
}

fn draw_overlay_chip(painter: &egui::Painter, anchor: Pos2, text: &str, align_right: bool) {
    let font = FontId::monospace(11.0);
    let galley = painter.layout_no_wrap(text.to_string(), font, Color32::from_rgb(0xe4, 0xe9, 0xf5));
    let size = galley.size() + Vec2::new(14.0, 8.0);
    let pos = if align_right {
        Pos2::new(anchor.x - size.x, anchor.y)
    } else {
        anchor
    };
    let rect = Rect::from_min_size(pos, size);
    painter.rect_filled(
        rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(10, 12, 17, 185),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, with_alpha(Color32::WHITE, 36)),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + Vec2::new(7.0, 4.0), galley, Color32::WHITE);
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_APP;
    visuals.window_fill = BG_PANEL;
    visuals.faint_bg_color = BG_INPUT;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x27, 0x2c, 0x3b);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x39, 0x41, 0x56));
    visuals.widgets.active.bg_fill = ACCENT_HOVER;
    visuals.selection.bg_fill = with_alpha(ACCENT, 80);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    ctx.set_visuals(visuals);
}
