mod sidebar;
mod timeline;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Layout, Margin,
    Panel, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Theme, Vec2,
};

use crate::media::decoder::{DecoderEvent, VideoEngine};
use crate::media::exporter::{ExportEvent, ExportJob};
use crate::media::{VideoMeta, init_ffmpeg};
use crate::state::{
    CLIP_COLORS, Clip, ClipRange, ExportSettings, PreviewMode, find_clip_at_time, fmt_time,
    map_gif_time_to_source, total_clip_duration, with_alpha,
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
    last_export_dir: Option<PathBuf>,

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
    last_scrub_target: Option<f64>,
    gif_caching_progress: Option<f32>,

    // Export state
    export_job: Option<ExportJob>,
    export_modal: Option<ExportModalState>,

    // Toast
    toast: Option<(String, Instant)>,
    fatal_error: Option<String>,
}

fn export_dir_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("LOCALAPPDATA"))
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("video-gif-stitcher").join("last_export_dir.txt"))
}

fn load_last_export_dir() -> Option<PathBuf> {
    let path = export_dir_config_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let p = PathBuf::from(raw.trim());
    if p.is_dir() { Some(p) } else { None }
}

fn save_last_export_dir(dir: &std::path::Path) {
    if let Some(cfg) = export_dir_config_path() {
        if let Some(parent) = cfg.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(cfg, dir.to_string_lossy().as_bytes());
    }
}

impl StitcherApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Use stock built-in egui visuals (default Dark; toggleable to Light in top bar).
        cc.egui_ctx.set_theme(Theme::Dark);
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
            last_export_dir: load_last_export_dir(),
            add_start_text: String::new(),
            add_end_text: String::new(),
            form_msg: String::new(),
            edit_buffers: std::collections::HashMap::new(),
            dragging_clip_id: None,
            zoom: 1.0,
            trimming: None,
            scrubbing: false,
            last_scrub_target: None,
            gif_caching_progress: None,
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
        self.last_scrub_target = Some(clamped);
        if self.meta.is_some() {
            self.engine.seek(clamped);
        }
    }

    /// Used during continuous mouse drag on the timeline / trim handle so holding
    /// the mouse still sends ZERO duplicate seeks and never jitters.
    pub fn scrub_to_time(&mut self, sec: f64) {
        let max_t = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let clamped = sec.clamp(0.0, max_t.max(0.0));
        if self
            .last_scrub_target
            .is_some_and(|prev| (prev - clamped).abs() < 0.04)
        {
            return;
        }
        self.current_time = clamped;
        self.last_scrub_target = Some(clamped);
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
            self.gif_caching_progress = None;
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

        // Remember the user's last export folder across exports and app restarts.
        if let Some(dir) = self
            .last_export_dir
            .as_deref()
            .filter(|d| d.is_dir())
            .or_else(|| meta.path.parent())
        {
            dialog = dialog.set_directory(dir);
        }

        let Some(out_path) = dialog.save_file() else {
            return;
        };

        if let Some(parent) = out_path.parent() {
            let parent_buf = parent.to_path_buf();
            self.last_export_dir = Some(parent_buf.clone());
            save_last_export_dir(&parent_buf);
        }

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
        let latest_gen = self.engine.current_seek_gen();
        for evt in self.engine.drain_events() {
            match evt {
                DecoderEvent::Opened(meta) => {
                    self.meta = Some(meta);
                }
                DecoderEvent::GifCaching { progress } => {
                    self.gif_caching_progress = Some(progress);
                }
                DecoderEvent::GifCacheReady => {
                    self.gif_caching_progress = None;
                }
                DecoderEvent::Frame(frame) => {
                    // Drop outdated frames from earlier seeks so the image never jumps backward.
                    if frame.seek_gen < latest_gen && frame.gif_time_sec.is_none() {
                        continue;
                    }
                    // Keep the playhead locked to the user's cursor while actively scrubbing/trimming.
                    if !self.scrubbing && self.trimming.is_none() {
                        self.current_time = frame.pts_sec;
                    }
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
        Panel::top("topbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("video-gif-stitcher");

                if let Some(meta) = self.meta.as_ref() {
                    ui.separator();
                    ui.label(&meta.file_name);
                    ui.weak(meta.display_meta());
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let export_enabled = self.meta.is_some()
                        && !self.clips.is_empty()
                        && self.export_job.is_none();
                    if ui
                        .add_enabled(
                            export_enabled,
                            egui::Button::new(format!("Export GIF ({total_gif:.1}s)")),
                        )
                        .clicked()
                    {
                        self.start_export(ctx);
                    }

                    if ui.button("Select Video").clicked() {
                        self.open_video_dialog();
                    }

                    ui.separator();

                    let is_dark = ctx.theme() == Theme::Dark;
                    let toggle_label = if is_dark { "Light" } else { "Dark" };
                    if ui
                        .button(toggle_label)
                        .on_hover_text("Toggle Dark / Light theme")
                        .clicked()
                    {
                        ctx.set_theme(if is_dark { Theme::Light } else { Theme::Dark });
                    }
                });
            });
        });
    }

    fn render_stage(&mut self, ui: &mut egui::Ui) {
        let total_gif = total_clip_duration(&self.clips);
        let duration = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let visuals = ui.visuals().clone();

        let active_match = if self.mode == PreviewMode::Gif {
            map_gif_time_to_source(&self.clips, self.gif_time).map(|(i, c, _)| (i, c.clone()))
        } else {
            find_clip_at_time(&self.clips, self.current_time).map(|(i, c)| (i, c.clone()))
        };

        // Stage header
        ui.horizontal(|ui| {
            let mut mode = self.mode;
            if ui
                .selectable_label(mode == PreviewMode::Source, "Source Video")
                .clicked()
            {
                mode = PreviewMode::Source;
            }
            if ui
                .selectable_label(mode == PreviewMode::Gif, "Stitched GIF Preview")
                .clicked()
            {
                mode = PreviewMode::Gif;
            }
            if mode != self.mode {
                self.set_mode(mode);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some((idx, ref clip)) = active_match {
                    ui.label(format!(
                        "Inside Clip {} · {} – {}",
                        idx + 1,
                        fmt_time(clip.start),
                        fmt_time(clip.end)
                    ));
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.0, clip.color);
                } else {
                    ui.weak(if self.mode == PreviewMode::Gif {
                        "No clips marked"
                    } else {
                        "Outside marked clips"
                    });
                }
            });
        });
        ui.separator();

        // Preview area (reserves space at bottom for transport bar)
        let avail = ui.available_size();
        let preview_h = (avail.y - 40.0).max(160.0);
        let (area_rect, area_resp) =
            ui.allocate_exact_size(Vec2::new(avail.x, preview_h), Sense::click());
        ui.painter()
            .rect_filled(area_rect, CornerRadius::same(4), visuals.extreme_bg_color);

        let aspect = if let Some(meta) = self.meta.as_ref() {
            if meta.width > 0 && meta.height > 0 {
                meta.width as f32 / meta.height as f32
            } else {
                16.0 / 9.0
            }
        } else {
            16.0 / 9.0
        };

        let pad = Vec2::new(16.0, 12.0);
        let max_box = (area_rect.size() - pad * 2.0).max(Vec2::splat(64.0));
        let frame_size = if max_box.x / max_box.y > aspect {
            Vec2::new(max_box.y * aspect, max_box.y)
        } else {
            Vec2::new(max_box.x, max_box.x / aspect)
        };
        let frame_rect = Rect::from_center_size(area_rect.center(), frame_size);

        if area_resp.clicked() {
            if self.meta.is_some() {
                self.toggle_play();
            } else {
                self.open_video_dialog();
            }
        }

        if let Some(tex) = self.preview_tex.as_ref() {
            ui.painter().image(
                tex.id(),
                frame_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );

            let top_left_text = if let Some((idx, ref clip)) = active_match {
                format!("CLIP {} · {:.1}s – {:.1}s", idx + 1, clip.start, clip.end)
            } else if self.mode == PreviewMode::Gif {
                "GIF PREVIEW EMPTY".into()
            } else {
                "SOURCE VIDEO".into()
            };
            draw_overlay_chip(
                ui.painter(),
                frame_rect.left_top() + Vec2::new(8.0, 8.0),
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
                frame_rect.right_top() + Vec2::new(-8.0, 8.0),
                &top_right_text,
                true,
            );

            if self.mode == PreviewMode::Gif {
                if let Some(p) = self.gif_caching_progress {
                    draw_overlay_chip(
                        ui.painter(),
                        frame_rect.left_bottom() + Vec2::new(8.0, -28.0),
                        &format!("Caching preview… {:.0}%", p * 100.0),
                        false,
                    );
                }
                draw_overlay_chip(
                    ui.painter(),
                    frame_rect.right_bottom() + Vec2::new(-8.0, -28.0),
                    &format!("Loop: {}", self.settings.loop_mode.label()),
                    true,
                );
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
                    .rect_filled(bar_bg, CornerRadius::ZERO, with_alpha(Color32::WHITE, 40));
                let bar_fill = Rect::from_min_max(
                    bar_bg.left_top(),
                    Pos2::new(bar_bg.left() + bar_bg.width() * pct, bar_bg.bottom()),
                );
                ui.painter()
                    .rect_filled(bar_fill, CornerRadius::ZERO, visuals.selection.bg_fill);
            }

            if !self.playing {
                let c = frame_rect.center();
                ui.painter()
                    .circle_filled(c, 24.0, Color32::from_rgba_unmultiplied(0, 0, 0, 150));
                let tri = vec![
                    c + Vec2::new(-6.0, -8.0),
                    c + Vec2::new(-6.0, 8.0),
                    c + Vec2::new(9.0, 0.0),
                ];
                ui.painter()
                    .add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
            }

            if let Some((_, ref clip)) = active_match {
                ui.painter().rect_stroke(
                    frame_rect,
                    CornerRadius::ZERO,
                    Stroke::new(2.0, clip.color),
                    egui::StrokeKind::Inside,
                );
            }
        } else {
            let c = frame_rect.center();
            ui.painter().text(
                c + Vec2::new(0.0, -12.0),
                Align2::CENTER_CENTER,
                "Drop a video here or click Select Video",
                FontId::proportional(16.0),
                visuals.text_color(),
            );
            ui.painter().text(
                c + Vec2::new(0.0, 12.0),
                Align2::CENTER_CENTER,
                "MP4 · MKV · MOV · WebM · AVI · HEVC",
                FontId::proportional(12.0),
                visuals.weak_text_color(),
            );
        }

        ui.separator();

        // Transport bar
        ui.horizontal(|ui| {
            let has_video = self.meta.is_some();
            if ui
                .add_enabled(has_video, egui::Button::new("◀|"))
                .on_hover_text("Previous frame (←)")
                .clicked()
            {
                self.playing = false;
                self.engine.pause();
                self.engine.step_frame(-1);
            }
            if ui
                .add_enabled(
                    has_video,
                    egui::Button::new(if self.playing { "Pause" } else { "Play" }),
                )
                .on_hover_text("Play / Pause (Space)")
                .clicked()
            {
                self.toggle_play();
            }
            if ui
                .add_enabled(has_video, egui::Button::new("|▶"))
                .on_hover_text("Next frame (→)")
                .clicked()
            {
                self.playing = false;
                self.engine.pause();
                self.engine.step_frame(1);
            }

            let timecode = if self.mode == PreviewMode::Gif && total_gif > 0.0 {
                format!("{} / {} GIF", fmt_time(self.gif_time), fmt_time(total_gif))
            } else {
                format!("{} / {}", fmt_time(self.current_time), fmt_time(duration))
            };
            ui.monospace(timecode);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(has_video, egui::Button::new("+ Add 3s Clip"))
                    .clicked()
                {
                    let s = self.current_time;
                    self.add_clip(s, s + 3.0);
                }

                if ui
                    .add_enabled(
                        has_video && self.pending_in.is_some(),
                        egui::Button::new("Mark End [O]"),
                    )
                    .clicked()
                {
                    self.mark_out();
                }

                if ui
                    .add_enabled(
                        has_video,
                        egui::Button::new("Mark Start [I]").selected(self.pending_in.is_some()),
                    )
                    .clicked()
                {
                    self.mark_in();
                }

                if let Some(in_t) = self.pending_in {
                    ui.colored_label(
                        visuals.warn_fg_color,
                        RichText::new(format!("IN {}", fmt_time(in_t))).monospace(),
                    );
                }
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
                .show(ctx, |ui| {
                    if modal.failed {
                        ui.colored_label(ui.visuals().error_fg_color, &modal.status);
                    } else {
                        ui.label(&modal.status);
                    }
                    ui.add_space(8.0);
                    ui.add(
                        egui::ProgressBar::new(modal.fraction)
                            .show_percentage(),
                    );
                    ui.add_space(8.0);
                    Frame::group(ui.style()).show(ui, |ui| {
                        ui.monospace(&modal.summary);
                    });
                    ui.add_space(10.0);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if modal.done {
                            if ui.button("Done").clicked() {
                                close = true;
                            }
                            if !modal.failed && !modal.cancelled {
                                if ui.button("Preview Stitched GIF").clicked() {
                                    close = true;
                                    open_preview = true;
                                }
                            }
                        } else if ui.button("Cancel").clicked() {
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
                Frame::popup(ui.style())
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.label(msg);
                    });
            });
    }
}

impl eframe::App for StitcherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.pump_events(&ctx);
        self.handle_shortcuts_and_drops(&ctx);

        if let Some(err) = self.fatal_error.clone() {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                });
            });
            return;
        }

        self.render_topbar(ui, &ctx);
        self.render_timeline(ui);
        self.render_sidebar(ui);

        egui::CentralPanel::default().show(ui, |ui| {
            self.render_stage(ui);
        });

        self.render_export_modal(&ctx);
        self.render_toast(&ctx);
    }
}

fn draw_overlay_chip(painter: &egui::Painter, anchor: Pos2, text: &str, align_right: bool) {
    let font = FontId::monospace(11.0);
    let galley = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);
    let size = galley.size() + Vec2::new(12.0, 6.0);
    let pos = if align_right {
        Pos2::new(anchor.x - size.x, anchor.y)
    } else {
        anchor
    };
    let rect = Rect::from_min_size(pos, size);
    painter.rect_filled(
        rect,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(0, 0, 0, 175),
    );
    painter.galley(rect.min + Vec2::new(6.0, 3.0), galley, Color32::WHITE);
}
