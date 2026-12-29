mod crop;
mod edits;
mod filmstrip;
mod icons;
mod prefs;
mod review;
use icons::Icon;
mod save;
mod settings;
mod sidebar;
mod theme;
mod timeline;
mod video;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Layout, Margin, Panel,
    Pos2, Rect, RichText, Sense, TextureHandle, TextureOptions, Theme, Vec2,
};

use crate::media::decoder::{DecoderEvent, VideoEngine};
use crate::media::exporter::{ExportEvent, ExportJob};
use crate::media::video::Format;
use crate::media::{VideoMeta, init_ffmpeg};
use crate::state::{
    CLIP_COLORS, Clip, ClipRange, ExportSettings, LoopMode, MIN_CLIP, PreviewMode, Sampling, Sheet,
    adjusted_range, clip_at, edit_time, fmt_time, map_gif_time_to_source, parse_time_input,
    step_length, total_clip_duration, uniform_ranges, with_alpha,
};

enum ExportStage {
    Configure,
    Rendering { fraction: f32, status: String },
    Review(Box<review::Review>),
    Error(String),
}

pub struct StitcherApp {
    engine: VideoEngine,
    meta: Option<VideoMeta>,
    preview_tex: Option<TextureHandle>,
    preview_size: [usize; 2],
    filmstrip: filmstrip::Filmstrip,

    current_time: f64,
    gif_time: f64,
    playing: bool,
    mode: PreviewMode,

    clips: Vec<Clip>,
    next_clip_id: u64,
    selected_clip_id: Option<u64>,
    pending_in: Option<f64>,
    /// Clips picked for deletion, separate from the clip at the playhead.
    selection: std::collections::BTreeSet<u64>,
    select_anchor: Option<u64>,
    undo: Vec<edits::Undo>,

    settings: ExportSettings,
    crop_editor: Option<crop::Editor>,
    custom_size: bool,
    video_format: Format,
    video_audio: bool,
    prefs: prefs::Store,
    last_export_dir: Option<PathBuf>,
    gif_dir: Option<PathBuf>,

    // Manual add range form state
    add_start_text: String,
    add_end_text: String,
    auto_count: u32,
    cut_length: f64,
    form_msg: String,

    // Inline clip edit buffers keyed by clip id
    edit_buffers: std::collections::HashMap<u64, (String, String)>,

    // Drag-to-reorder state
    dragging_clip_id: Option<u64>,

    // Timeline state
    zoom: f32,
    trimming: Option<(u64, bool)>, // (clip_id, is_start_edge)
    scrubbing: bool,
    pin_grab: Option<(f32, f64)>,
    last_scrub_target: Option<f64>,
    gif_caching_progress: Option<f32>,
    follow_playhead: bool,
    timeline_offset: f32,
    pinned_seek: Option<u64>,
    held_adjustment: Option<(f64, Instant)>,

    // Export state
    export_job: Option<ExportJob>,
    export_modal: Option<ExportStage>,
    video_dialog: Option<video::Dialog>,

    // Toast
    toast: Option<(String, Instant)>,
    toast_undo: bool,
    fatal_error: Option<String>,
}

impl StitcherApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self::from_context(&cc.egui_ctx);
        app.restore_prefs(&cc.egui_ctx);
        app
    }

    fn from_context(ctx: &egui::Context) -> Self {
        theme::follow_system(ctx);
        for theme in [Theme::Dark, Theme::Light] {
            ctx.style_mut_of(theme, |style| {
                style.spacing.button_padding = Vec2::new(9.0, 5.0);
                style.spacing.item_spacing = Vec2::new(7.0, 5.0);
                style.spacing.interact_size.y = 25.0;
            });
        }
        let fatal_error = init_ffmpeg().err();
        let engine = VideoEngine::new(ctx.clone());

        Self {
            engine,
            meta: None,
            preview_tex: None,
            preview_size: [0, 0],
            filmstrip: Default::default(),
            current_time: 0.0,
            gif_time: 0.0,
            playing: false,
            mode: PreviewMode::Source,
            clips: Vec::new(),
            next_clip_id: 1,
            selected_clip_id: None,
            pending_in: None,
            selection: Default::default(),
            select_anchor: None,
            undo: Vec::new(),
            settings: ExportSettings::default(),
            crop_editor: None,
            custom_size: false,
            video_format: Format::Mp4,
            video_audio: true,
            prefs: Default::default(),
            last_export_dir: save::load_last_export_dir(),
            gif_dir: save::gif_folder(),
            add_start_text: String::new(),
            add_end_text: String::new(),
            auto_count: 9,
            cut_length: 0.5,
            form_msg: String::new(),
            edit_buffers: std::collections::HashMap::new(),
            dragging_clip_id: None,
            zoom: 1.0,
            trimming: None,
            scrubbing: false,
            pin_grab: None,
            last_scrub_target: None,
            gif_caching_progress: None,
            follow_playhead: false,
            timeline_offset: 0.0,
            pinned_seek: None,
            held_adjustment: None,
            export_job: None,
            export_modal: None,
            video_dialog: None,
            toast: None,
            toast_undo: false,
            fatal_error,
        }
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(2)));
        self.toast_undo = false;
    }

    pub fn open_video_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Select Video File")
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
        self.timeline_offset = 0.0;
        self.clips.clear();
        self.edit_buffers.clear();
        self.selected_clip_id = None;
        self.selection.clear();
        self.select_anchor = None;
        self.undo.clear();
        self.form_msg.clear();
        self.filmstrip = Default::default();
        self.preview_tex = None;
        self.meta = None;
        self.gif_caching_progress = None;
        self.pinned_seek = None;
        self.held_adjustment = None;
        self.last_scrub_target = None;
        self.settings.crop = None;
        self.crop_editor = None;
        self.engine.open(path.clone());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "video".into());
        self.show_toast(format!("Opening {name}..."));
    }

    // Clip review always uses source timing, independent of the GIF encoder.
    fn preview_rate(&self) -> Sampling {
        Sampling {
            fps: self
                .meta
                .as_ref()
                .map_or(30, |m| m.fps.round().clamp(1.0, 60.0) as u32),
            speed_pct: 100,
        }
    }

    fn sync_gif_settings_to_engine(&self) {
        if self.mode == PreviewMode::Gif {
            let ranges = self.clip_ranges();
            self.engine
                .update_gif_settings(ranges, LoopMode::Forever, self.preview_rate());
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
        let s = start.max(0.0);
        let e = end.min(dur);
        if e - s < MIN_CLIP - 1e-6 {
            self.show_toast("Clip must be at least 0.2s long");
            return false;
        }
        self.pause_for_edit();
        self.insert_clip(s, e);
        self.jump_to_time(s);
        self.show_toast(format!("Added clip {} ({s:.1}–{e:.1}s)", self.clips.len()));
        true
    }

    fn insert_clip(&mut self, s: f64, e: f64) {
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
            .insert(clip.id, (edit_time(s), edit_time(e)));
        self.clips.push(clip);
    }

    fn pause_for_edit(&mut self) {
        self.engine.pause();
        self.playing = false;
        self.mode = PreviewMode::Source;
        self.gif_caching_progress = None;
    }

    /// The bar under the video holds Auto cut unless the window is too narrow.
    /// Then it moves to the sidebar, so the time and cut buttons always fit.
    fn auto_cut_in_bar(ctx: &egui::Context) -> bool {
        ctx.content_rect().width() >= 1290.0
    }

    fn auto_cut_controls(&mut self, ui: &mut egui::Ui) {
        let order = if ui.layout().prefer_right_to_left() {
            [2, 1, 0]
        } else {
            [0, 1, 2]
        };
        for part in order {
            match part {
                0 => self.auto_cut_button(ui),
                1 => settings::count_box(
                    ui,
                    "auto_count",
                    &mut self.auto_count,
                    crate::state::MAX_AUTO_CLIPS,
                ),
                _ => {
                    ui.label("sections");
                }
            }
        }
    }

    fn auto_cut_button(&mut self, ui: &mut egui::Ui) {
        let count = self.auto_count;
        let old = self.clips.len();
        let response = icons::scissor_button(
            ui,
            self.meta.is_some(),
            false,
            icons::Badge::Auto,
            "Auto cut",
        )
        .on_hover_text(format!(
            "Cut {count} sections of {}s, spread evenly across the video",
            self.cut_length
        ));
        let mut replace = None;
        if old == 0 {
            if response.clicked() {
                replace = Some(false);
            }
        } else {
            // Never drop existing clips on a single click.
            egui::Popup::menu(&response).show(|ui| {
                if ui
                    .button(format!("Replace all {old} with {count} new"))
                    .clicked()
                {
                    replace = Some(true);
                }
                if ui.button(format!("Keep {old} and add {count}")).clicked() {
                    replace = Some(false);
                }
            });
        }
        if let Some(replace) = replace {
            self.auto_cut(replace);
        }
    }

    /// Cut equal clips evenly across the whole video.
    fn auto_cut(&mut self, replace: bool) {
        let Some(duration) = self.meta.as_ref().map(|m| m.duration) else {
            return;
        };
        let ranges = match uniform_ranges(duration, self.cut_length, self.auto_count) {
            Ok(ranges) => ranges,
            Err(msg) => {
                self.show_toast(msg);
                return;
            }
        };
        self.pause_for_edit();
        self.pending_in = None;
        let removed = self.take_clips(|_| replace);
        if replace {
            self.gif_time = 0.0;
        }
        let first = self.clips.len();
        for (start, end) in ranges {
            self.insert_clip(start, end);
        }
        let clip = &self.clips[first];
        let start = clip.start;
        self.selected_clip_id = Some(clip.id);
        self.jump_to_time(start);
        let n = self.auto_count;
        self.show_toast(format!("Added {n} clip{}", if n == 1 { "" } else { "s" }));
        let added = self.clips[first..].iter().map(|c| c.id).collect();
        let message = format!("Replaced {} clips with {n} new", removed.len());
        self.offer_undo(removed, added, message);
    }

    fn adjust_clip_end(&mut self, delta: f64) {
        let Some(duration) = self.meta.as_ref().map(|m| m.duration) else {
            return;
        };
        self.pause_for_edit();
        let idx = clip_at(&self.clips, self.current_time, self.selected_clip_id);
        let range = adjusted_range(
            idx.map(|i| &self.clips[i]),
            self.current_time,
            duration,
            delta,
        );
        let (start, end) = match range {
            Ok(range) => range,
            Err(msg) => {
                self.show_toast(msg);
                return;
            }
        };
        if let Some(i) = idx {
            let clip = &mut self.clips[i];
            let unchanged = (clip.end - end).abs() < 1e-6;
            clip.end = end;
            self.selected_clip_id = Some(clip.id);
            self.edit_buffers
                .insert(clip.id, (edit_time(start), edit_time(end)));
            if unchanged {
                self.show_toast(if delta > 0.0 {
                    "End of video"
                } else {
                    "Minimum clip length is 0.2s"
                });
            }
        } else {
            self.insert_clip(start, end);
        }
        self.pending_in = None;
        self.jump_to_time(end);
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
        self.follow_playhead = true;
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
                    LoopMode::Forever,
                    self.preview_rate(),
                    self.gif_time,
                );
            } else {
                self.jump_to_time(clip.start);
            }
        } else {
            self.jump_to_time(clip.start);
        }
    }

    pub fn jump_to_time(&mut self, sec: f64) {
        self.follow_playhead = true;
        let max_t = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let clamped = sec.clamp(0.0, max_t.max(0.0));
        self.current_time = clamped;
        self.last_scrub_target = Some(clamped);
        if self.meta.is_some() {
            self.pinned_seek = Some(self.engine.seek(clamped));
        }
    }

    /// Used during continuous mouse drag on the timeline / trim handle so holding
    /// the mouse still sends ZERO duplicate seeks and never jitters.
    pub fn scrub_to_time(&mut self, sec: f64) {
        let max_t = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let clamped = sec.clamp(0.0, max_t.max(0.0));
        if self
            .last_scrub_target
            .is_some_and(|prev| self.pin_grab.is_none() && (prev - clamped).abs() < 0.04)
        {
            return;
        }
        self.current_time = clamped;
        self.last_scrub_target = Some(clamped);
        if self.meta.is_some() {
            self.pinned_seek = Some(self.engine.seek(clamped));
        }
    }

    pub fn set_mode(&mut self, mode: PreviewMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.pinned_seek = None;
        if mode == PreviewMode::Gif {
            self.gif_time = 0.0;
            if !self.clips.is_empty() && self.meta.is_some() {
                self.playing = true;
                self.engine.play_gif(
                    self.clip_ranges(),
                    LoopMode::Forever,
                    self.preview_rate(),
                    0.0,
                );
            } else {
                self.playing = false;
                self.engine.pause();
                self.show_toast("Add a clip to preview the sequence");
            }
        } else {
            self.gif_caching_progress = None;
            self.playing = false;
            self.engine.pause();
            if self.meta.is_some() {
                self.jump_to_time(self.current_time);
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
            self.gif_caching_progress = None;
            self.engine.pause();
        } else if self.mode == PreviewMode::Gif {
            if self.clips.is_empty() {
                self.show_toast("Add a clip to preview the sequence");
                return;
            }
            let total = total_clip_duration(&self.clips);
            if self.gif_time >= total - 1e-6 {
                self.gif_time = 0.0;
            }
            self.playing = true;
            self.engine.play_gif(
                self.clip_ranges(),
                LoopMode::Forever,
                self.preview_rate(),
                self.gif_time,
            );
        } else {
            self.playing = true;
            self.pinned_seek = None;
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
        let t = self.current_time;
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

    pub fn open_export_popup(&mut self) {
        if self.meta.is_none() || self.clips.is_empty() {
            return;
        }
        if self.playing {
            self.toggle_play();
        }
        self.gif_caching_progress = None;
        // Grow a remembered grid when clips were added since the last export.
        if let Some(sheet) = &mut self.settings.sheet
            && sheet.cells() < self.clips.len()
        {
            *sheet = Sheet::for_clips(self.clips.len());
        }
        self.export_modal = Some(ExportStage::Configure);
    }

    fn create_gif(&mut self, ctx: &egui::Context) {
        let Some(meta) = &self.meta else {
            return;
        };
        if self.clips.is_empty() || self.export_job.is_some() {
            return;
        }
        self.export_modal = Some(ExportStage::Rendering {
            fraction: 0.0,
            status: "Preparing frames…".into(),
        });
        self.export_job = Some(ExportJob::start(
            meta.path.clone(),
            self.clip_ranges(),
            self.settings,
            ctx.clone(),
        ));
    }

    fn pump_events(&mut self, ctx: &egui::Context) {
        self.filmstrip.pump(ctx);
        let latest_gen = self.engine.current_seek_gen();
        let events = self.engine.drain_events();
        // If rendering fell behind, upload only the latest available frame.
        let newest = events.iter().rposition(|evt| matches!(evt, DecoderEvent::Frame(frame)
            if frame.seek_gen == latest_gen && (frame.gif_time_sec.is_none() || (self.mode == PreviewMode::Gif && self.playing))));
        for (index, evt) in events.into_iter().enumerate() {
            match evt {
                DecoderEvent::Opened(meta) => {
                    self.filmstrip = filmstrip::Filmstrip::open(&meta, ctx);
                    self.meta = Some(meta);
                }
                DecoderEvent::GifCaching { progress } => {
                    if self.mode == PreviewMode::Gif && self.playing {
                        self.gif_caching_progress = Some(progress);
                    }
                }
                DecoderEvent::GifCacheReady => {
                    self.gif_caching_progress = None;
                }
                DecoderEvent::Frame(frame) => {
                    if Some(index) != newest {
                        continue;
                    }
                    // The requested cut can fall between frames, or exactly at EOF.
                    // Display the decoded image without shifting a paused playhead.
                    if !self.scrubbing
                        && self.trimming.is_none()
                        && (self.playing || self.pinned_seek != Some(frame.seek_gen))
                    {
                        self.current_time = frame.pts_sec;
                    }
                    if let Some(gt) = frame.gif_time_sec {
                        self.gif_time = gt;
                        if let Some((_, _, time)) = map_gif_time_to_source(&self.clips, gt) {
                            self.current_time = time;
                        }
                    }
                    // Highlight whichever clip is currently playing (tracks live playback!).
                    if self.mode == PreviewMode::Gif {
                        if let Some(cidx) = frame.clip_index {
                            if let Some(clip) = self.clips.get(cidx) {
                                self.selected_clip_id = Some(clip.id);
                            }
                        }
                    } else if !self.clips.is_empty() && !self.scrubbing && self.trimming.is_none() {
                        self.selected_clip_id =
                            clip_at(&self.clips, self.current_time, self.selected_clip_id)
                                .map(|i| self.clips[i].id);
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
                DecoderEvent::PlaybackEnded => {
                    self.playing = false;
                }
                DecoderEvent::Error(e) => {
                    self.show_toast(e);
                }
            }
        }

        if let Some(job) = self.export_job.as_ref() {
            for event in job.drain() {
                let stage =
                    match event {
                        ExportEvent::Progress { fraction, status } => {
                            self.export_modal = Some(ExportStage::Rendering { fraction, status });
                            continue;
                        }
                        ExportEvent::Done(draft) => ExportStage::Review(Box::new(
                            review::Review::new(draft, ctx, self.settings),
                        )),
                        ExportEvent::Cancelled => ExportStage::Configure,
                        ExportEvent::Error(e) => ExportStage::Error(e),
                    };
                self.export_modal = Some(stage);
                self.export_job = None;
                break;
            }
        }
    }

    fn modal_open(&self) -> bool {
        self.video_dialog.is_some() || self.crop_editor.is_some() || self.export_modal.is_some()
    }

    fn handle_shortcuts_and_drops(&mut self, ctx: &egui::Context) {
        if self.modal_open() {
            return;
        }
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

        if ctx.egui_wants_keyboard_input() {
            return;
        }

        let (undo, delete, escape) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z),
                i.key_pressed(egui::Key::Delete),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if undo {
            self.undo_delete();
        } else if delete {
            self.delete_selected();
        } else if escape {
            self.selection.clear();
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
        } else if (left || right) && self.meta.is_some() {
            self.step_frame(if left { -1 } else { 1 });
        }
    }

    fn step_frame(&mut self, delta: i32) {
        self.playing = false;
        self.engine.pause();
        self.gif_caching_progress = None;
        if self.mode == PreviewMode::Gif {
            let total = total_clip_duration(&self.clips);
            self.gif_time =
                (self.gif_time + delta as f64 * self.preview_rate().step()).clamp(0.0, total);
            if let Some((_, c, src)) = map_gif_time_to_source(&self.clips, self.gif_time) {
                self.selected_clip_id = Some(c.id);
                self.jump_to_time(src);
            }
        } else {
            self.engine.step_frame(delta);
        }
    }

    fn render_topbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        Panel::top("topbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(38.0);
                ui.label(RichText::new("GIF Stitcher").strong().size(17.0));
                ui.weak(concat!("v", env!("CARGO_PKG_VERSION")));

                if let Some(meta) = self.meta.as_ref() {
                    ui.separator();
                    let wide = ui.available_width() > 850.0;
                    let width = (ui.available_width() - if wide { 670.0 } else { 450.0 })
                        .clamp(80.0, 380.0);
                    ui.add_sized([width, 24.0], egui::Label::new(&meta.file_name).truncate())
                        .on_hover_text(meta.path.display().to_string());
                    if wide {
                        ui.weak(meta.display_meta());
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let export_enabled =
                        self.meta.is_some() && !self.clips.is_empty() && self.export_job.is_none();
                    if ui
                        .add_enabled(export_enabled, primary_button("Create GIF…"))
                        .clicked()
                    {
                        self.open_export_popup();
                    }

                    if ui
                        .add_enabled(export_enabled, egui::Button::new("Save video…"))
                        .on_hover_text("Export the clips at source resolution and frame rate")
                        .clicked()
                    {
                        self.open_video_export();
                    }
                    if ui.button("Open video").clicked() {
                        self.open_video_dialog();
                    }

                    ui.separator();

                    theme::menu(ui, ctx);
                });
            });
        });
    }

    // Use source dimensions for both views. Small thumbnail textures can
    // be rounded to even pixels, so their aspect is only approximate.
    fn fit_source_frame(&self, bounds: Rect) -> Rect {
        let source = self
            .meta
            .as_ref()
            .filter(|m| m.width > 0 && m.height > 0)
            .map_or(Vec2::new(16.0, 9.0), |m| {
                Vec2::new(m.width as f32, m.height as f32)
            });
        let scale = (bounds.width() / source.x)
            .min(bounds.height() / source.y)
            .max(0.0);
        Rect::from_center_size(bounds.center(), source * scale)
    }

    fn render_stage(&mut self, ui: &mut egui::Ui) {
        let total_gif = total_clip_duration(&self.clips);
        let duration = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let visuals = ui.visuals().clone();

        let active_match = if self.mode == PreviewMode::Gif {
            map_gif_time_to_source(&self.clips, self.gif_time).map(|(i, c, _)| (i, c.clone()))
        } else {
            clip_at(&self.clips, self.current_time, self.selected_clip_id)
                .map(|i| (i, self.clips[i].clone()))
        };

        // Stage header
        ui.horizontal(|ui| {
            let mut mode = self.mode;
            if ui
                .selectable_label(mode == PreviewMode::Source, "Source video")
                .clicked()
            {
                mode = PreviewMode::Source;
            }
            if ui
                .add_enabled(
                    !self.clips.is_empty(),
                    egui::Button::selectable(mode == PreviewMode::Gif, "Stitched preview"),
                )
                .clicked()
            {
                mode = PreviewMode::Gif;
            }
            if mode != self.mode {
                self.set_mode(mode);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.mode == PreviewMode::Gif {
                    ui.weak(format!("{} clips", self.clips.len()));
                } else if let Some(in_t) = self.pending_in {
                    ui.colored_label(
                        visuals.warn_fg_color,
                        format!("Start at {}", fmt_time(in_t)),
                    );
                } else if let Some((idx, ref clip)) = active_match {
                    ui.label(format!("Clip {}  ·  {:.1}s", idx + 1, clip.duration()));
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.0, clip.color);
                }
            });
        });
        ui.separator();

        // Preview area (reserves space at bottom for transport bar)
        let avail = ui.available_size();
        let preview_h = (avail.y - 48.0).max(120.0);
        let (area_rect, area_resp) =
            ui.allocate_exact_size(Vec2::new(avail.x, preview_h), Sense::click());
        ui.painter()
            .rect_filled(area_rect, CornerRadius::same(4), visuals.extreme_bg_color);

        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let frame_rect = self.fit_source_frame(area_rect.shrink(2.0));

        if area_resp.clicked() {
            if self.meta.is_some() {
                self.toggle_play();
            } else {
                self.open_video_dialog();
            }
        }

        if let Some(tex) = self.preview_tex.as_ref() {
            ui.painter().image(tex.id(), frame_rect, uv, Color32::WHITE);

            if self.mode == PreviewMode::Gif {
                if let Some(p) = self.gif_caching_progress {
                    draw_overlay_chip(
                        ui.painter(),
                        frame_rect.left_bottom() + Vec2::new(8.0, -28.0),
                        &format!("Caching preview… {:.0}%", p * 100.0),
                    );
                }
                let pct = if total_gif > 0.0 {
                    (self.gif_time / total_gif).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                let bar_bg = Rect::from_min_max(
                    Pos2::new(frame_rect.left(), frame_rect.bottom() - 3.0),
                    frame_rect.right_bottom(),
                );
                ui.painter().rect_filled(
                    bar_bg,
                    CornerRadius::ZERO,
                    with_alpha(Color32::WHITE, 40),
                );
                let bar_fill = Rect::from_min_max(
                    bar_bg.left_top(),
                    Pos2::new(bar_bg.left() + bar_bg.width() * pct, bar_bg.bottom()),
                );
                ui.painter()
                    .rect_filled(bar_fill, CornerRadius::ZERO, visuals.selection.bg_fill);
            }
        } else {
            let c = frame_rect.center();
            ui.painter().text(
                c,
                Align2::CENTER_CENTER,
                "Drop a video here or click to open",
                FontId::proportional(16.0),
                visuals.text_color(),
            );
        }

        ui.separator();

        // Transport bar
        ui.horizontal(|ui| {
            let has_video = self.meta.is_some();
            if icons::button(ui, has_video, Icon::Previous, "Previous frame (Left arrow)").clicked()
            {
                self.step_frame(-1);
            }
            let (symbol, tip) = if self.playing {
                (Icon::Pause, "Pause (Space)")
            } else {
                (Icon::Play, "Play (Space)")
            };
            if icons::button(ui, has_video, symbol, tip).clicked() {
                self.toggle_play();
            }
            if icons::button(ui, has_video, Icon::Next, "Next frame (Right arrow)").clicked() {
                self.step_frame(1);
            }

            let timecode = if self.mode == PreviewMode::Gif && total_gif > 0.0 {
                format!("{} / {}", fmt_time(self.gif_time), fmt_time(total_gif))
            } else {
                format!("{} / {}", fmt_time(self.current_time), fmt_time(duration))
            };
            // Leave room for the cut buttons in a small window.
            let short = timecode.split(" / ").next().unwrap_or_default().to_owned();
            let narrow = avail.x < 640.0;
            ui.monospace(if narrow { &short } else { &timecode })
                .on_hover_text(&timecode);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let active = clip_at(&self.clips, self.current_time, self.selected_clip_id);
                if Self::auto_cut_in_bar(ui.ctx()) {
                    self.auto_cut_controls(ui);
                    ui.separator();
                }
                let length = self.cut_length;
                for (delta, tip) in [
                    (
                        length,
                        "Start a clip here or extend the current clip. Hold to repeat.",
                    ),
                    (
                        -length,
                        "Trim the current clip from its end. Minimum length is 0.2s.",
                    ),
                ] {
                    let extend = delta > 0.0;
                    let sign = if extend { "+" } else { "−" };
                    let response = icons::scissor_button(
                        ui,
                        has_video && (extend || active.is_some()),
                        extend,
                        icons::Badge::Length,
                        &format!("{sign}{length}s"),
                    )
                    .on_hover_text(tip);
                    let now = Instant::now();
                    let held = self.held_adjustment.filter(|(d, _)| *d == delta);
                    if response.is_pointer_button_down_on() {
                        if held.is_none_or(|(_, next)| now >= next) {
                            self.adjust_clip_end(delta);
                            ui.ctx().request_repaint();
                            let delay = if held.is_some() { 180 } else { 450 };
                            self.held_adjustment =
                                Some((delta, now + Duration::from_millis(delay)));
                        }
                        ui.ctx().request_repaint_after(Duration::from_millis(40));
                    } else if held.is_some() {
                        self.held_adjustment = None;
                    } else if response.clicked() {
                        self.adjust_clip_end(delta);
                        ui.ctx().request_repaint();
                    }
                }
                match icons::stepper(ui, "cut length") {
                    0 => {}
                    dir => self.cut_length = step_length(length, dir > 0).min(MAX_CUT_LENGTH),
                }
                if let Some(typed) = settings::edit_box(ui, "cut_length", length.to_string(), 34.0)
                    .and_then(|text| parse_time_input(&text))
                {
                    self.cut_length =
                        (typed.clamp(MIN_CLIP, MAX_CUT_LENGTH) * 1000.0).round() / 1000.0;
                }
                ui.separator();

                if icons::cut_button(ui, has_video && self.pending_in.is_some(), false, false)
                    .clicked()
                {
                    self.mark_out();
                }
                if icons::cut_button(ui, has_video, true, self.pending_in.is_some()).clicked() {
                    self.mark_in();
                }
            });
        });
    }

    fn render_export_modal(&mut self, ctx: &egui::Context) {
        let Some(meta) = &self.meta else {
            return;
        };
        let source = (meta.width, meta.height);
        let fps = meta.fps;
        let Some(mut stage) = self.export_modal.take() else {
            return;
        };
        let cropping = self.crop_editor.is_some();
        let rendering = matches!(stage, ExportStage::Rendering { .. });
        let mut close = false;
        let mut crop = false;
        let mut create = false;
        let mut save_action = None;
        let response = egui::Modal::new(egui::Id::unique("export")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 60.0).min(820.0));
            let height = (ctx.content_rect().height() - 384.0).clamp(160.0, 540.0);
            ui.heading("GIF settings");
            ui.separator();
            crop = ui
                .add_enabled_ui(!rendering && !cropping, |ui| {
                    settings::configure(
                        ui,
                        &mut self.settings,
                        &mut self.custom_size,
                        &self.clips,
                        source,
                        fps,
                    )
                })
                .inner;
            ui.separator();
            if cropping {
                self.render_crop_editor(ui, height);
                return;
            }
            let stale =
                matches!(&stage,ExportStage::Review(review) if review.requested!=self.settings);
            ui.horizontal(|ui| {
                ui.strong("GIF preview");
                if stale {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "Settings changed. Update the GIF before saving.",
                    );
                }
            });
            match &mut stage {
                ExportStage::Review(review) => {
                    let dimensions = review.draft.actual.resolved_dims(source.0, source.1);
                    review.show(ui, dimensions, height);
                }
                _ => {
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), height),
                        Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, 5.0, ui.visuals().extreme_bg_color);
                    let (label, color) = match &stage {
                        ExportStage::Rendering { status, .. } => {
                            (status.as_str(), ui.visuals().text_color())
                        }
                        ExportStage::Error(_) => {
                            ("Could not create GIF", ui.visuals().error_fg_color)
                        }
                        _ => (
                            "Create a GIF to preview it here",
                            ui.visuals().weak_text_color(),
                        ),
                    };
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        label,
                        egui::FontId::proportional(15.0),
                        color,
                    );
                    ui.allocate_ui(Vec2::new(ui.available_width(), 48.0), |ui| match &stage {
                        ExportStage::Rendering { fraction, .. } => {
                            ui.add(egui::ProgressBar::new(*fraction).show_percentage());
                        }
                        ExportStage::Error(e) => {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                        }
                        _ => {
                            ui.weak("You can review the animation and file size before saving.");
                        }
                    });
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                if !rendering {
                    if ui
                        .button("Choose folder…")
                        .on_hover_text("Choose the default folder for timestamped GIFs")
                        .clicked()
                    {
                        save_action = Some(save::Action::ChooseFolder);
                    }
                    let folder = self
                        .gif_dir
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "Select a folder for Save".into());
                    let width = (ui.available_width() - 300.0).max(72.0);
                    ui.add_sized([width, 25.0], egui::Label::new(&folder).truncate())
                        .on_hover_text(&folder);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if rendering {
                        if ui.button("Cancel").clicked()
                            && let Some(job) = &self.export_job
                        {
                            job.cancel();
                        }
                        return;
                    }
                    // Lay out from the right edge so Close stays in the same place.
                    close = ui.button("Close").clicked();
                    if matches!(stage, ExportStage::Review(_)) && !stale {
                        if ui
                            .button("Save As…")
                            .on_hover_text("Choose the filename and location for this GIF")
                            .clicked()
                        {
                            save_action = Some(save::Action::As);
                        }
                        if ui
                            .add(primary_button("Save"))
                            .on_hover_text("Save a new GIF with a timestamp in the selected folder")
                            .clicked()
                        {
                            save_action = Some(save::Action::Quick);
                        }
                    } else {
                        create = ui
                            .add(primary_button(if stale {
                                "Update GIF"
                            } else {
                                "Create GIF"
                            }))
                            .clicked();
                    }
                });
            });
        });
        if !cropping
            && matches!(stage, ExportStage::Configure | ExportStage::Error(_))
            && response.should_close()
        {
            close = true;
        }
        if !close {
            self.export_modal = Some(stage);
        }
        if crop {
            self.begin_crop();
        } else if create {
            self.create_gif(ctx);
        } else if let Some(action) = save_action {
            self.gif_save_action(action);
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
        let undo = self.toast_undo && !self.modal_open();
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -24.0))
            .order(egui::Order::Foreground)
            .interactable(undo)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(msg);
                            if undo && ui.button("Undo").on_hover_text("Ctrl+Z").clicked() {
                                self.undo_delete();
                            }
                        });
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

        if self.video_dialog.is_some() {
            self.render_video_export(&ctx);
        } else {
            self.render_export_modal(&ctx);
        }
        self.render_toast(&ctx);
        self.save_prefs(&ctx);
    }
}

const MAX_CUT_LENGTH: f64 = 600.0;
const PRIMARY_FILL: Color32 = Color32::from_rgb(29, 99, 195);

fn primary_button(label: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label.into()).strong().color(Color32::WHITE)).fill(PRIMARY_FILL)
}

fn draw_overlay_chip(painter: &egui::Painter, anchor: Pos2, text: &str) {
    let font = FontId::monospace(11.0);
    let galley = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);
    let size = galley.size() + Vec2::new(12.0, 6.0);
    let rect = Rect::from_min_size(anchor, size);
    painter.rect_filled(
        rect,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(0, 0, 0, 175),
    );
    painter.galley(rect.min + Vec2::new(6.0, 3.0), galley, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(ctx: &egui::Context) -> StitcherApp {
        let mut app = StitcherApp::from_context(ctx);
        app.meta = Some(VideoMeta {
            path: PathBuf::from("test.mp4"),
            file_name: "test.mp4".into(),
            duration: 12.04,
            start_time_sec: 0.0,
            width: 640,
            height: 360,
            fps: 30.0,
            codec_name: "H264".into(),
            time_base: ffmpeg_the_third::Rational::new(1, 30),
        });
        app
    }

    #[test]
    fn timeline_preserves_the_full_source_frame_at_every_zoom() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        // A 4:3 cell should neither crop a wide shot nor widen a vertical one.
        let cell = Rect::from_min_size(Pos2::new(14.0, 7.0), Vec2::new(80.0, 60.0));
        for (w, h) in [(1920, 1080), (640, 480), (1080, 1920), (512, 512)] {
            let meta = app.meta.as_mut().unwrap();
            (meta.width, meta.height) = (w, h);
            let aspect = w as f32 / h as f32;
            let fit = app.fit_source_frame(cell);
            assert_eq!(fit.center(), cell.center());
            assert!((fit.width() / fit.height() - aspect).abs() < 0.0001);
            assert!(cell.contains_rect(fit));
            let (tw, th) = crate::media::fit_width(w, h, 160);
            let tex = ctx.load_texture(
                "thumb",
                ColorImage::filled([tw as usize, th as usize], Color32::WHITE),
                TextureOptions::LINEAR,
            );
            app.filmstrip = Default::default();
            app.filmstrip.insert(0.0, tex.clone());
            let mut previous = 0;
            for zoom in [1.0, 2.0, 4.0, 8.0, 16.0] {
                app.zoom = zoom;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                        ..Default::default()
                    },
                    |ui| app.render_timeline(ui),
                );
                out.textures_delta.clear();
                let mut right = None;
                for mesh in out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) if m.texture_id == tex.id() => Some(m),
                    _ => None,
                }) {
                    let rect = mesh.calc_bounds();
                    assert!((rect.width() / rect.height() - aspect).abs() < 0.001);
                    assert!(mesh.vertices.iter().any(|v| v.uv == Pos2::ZERO));
                    assert!(mesh.vertices.iter().any(|v| v.uv == Pos2::new(1.0, 1.0)));
                    if let Some(right) = right {
                        assert!(rect.left() - right < 0.01, "gap between frames");
                    }
                    right = Some(rect.right());
                }
                assert!(right.expect("visible frames") >= 951.0);
                // Each zoom level asks for finer frames, not the same ones again.
                let step = app
                    .filmstrip
                    .requested()
                    .windows(2)
                    .map(|k| k[1] - k[0])
                    .min()
                    .unwrap();
                assert!(previous == 0 || step < previous);
                previous = step;
            }
        }
    }

    #[test]
    fn wheel_zoom_keeps_the_time_under_the_pointer() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let mut time = 0.0;
        let mut render = |app: &mut StitcherApp, events| {
            time += 0.1;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| app.render_timeline(ui),
            );
            out.textures_delta.clear();
        };
        let pointer = Pos2::new(700.0, 500.0);
        render(&mut app, vec![egui::Event::PointerMoved(pointer)]);
        render(&mut app, vec![]);
        // The track spans 8..952 at this window size.
        let under = |app: &StitcherApp| {
            (app.timeline_offset + pointer.x - 8.0) as f64 / (944.0 * app.zoom) as f64
        };
        let before = under(&app);
        let mut wheel = |app: &mut StitcherApp, y| {
            render(
                app,
                vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    delta: Vec2::new(0.0, y),
                    modifiers: Default::default(),
                }],
            );
            for _ in 0..10 {
                render(app, vec![]);
            }
        };
        wheel(&mut app, 200.0);
        assert!(app.zoom > 1.5);
        assert!((under(&app) - before).abs() < 0.002);
        assert_eq!(app.current_time, 0.0);
        wheel(&mut app, -2000.0);
        assert_eq!((app.zoom, app.timeline_offset), (1.0, 0.0));
    }

    #[test]
    fn sidebar_actions_stay_above_the_scrolling_cards() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        for i in 0..18 {
            let t = i as f64 * 0.5;
            assert!(app.add_clip(t, t + 0.4));
        }
        let render = |app: &mut StitcherApp, events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                    events,
                    ..Default::default()
                },
                |ui| app.render_sidebar(ui),
            );
            out.textures_delta.clear();
            out
        };
        let find = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .find_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape
                        && t.galley.text().starts_with(label)
                    {
                        let center = t.pos + t.galley.size() * 0.5;
                        if s.clip_rect.contains(center) {
                            return Some(center);
                        }
                    }
                    None
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        render(&mut app, vec![]);
        let before = render(&mut app, vec![]);
        let clear = find(&before, "Clear all");
        let hint = find(&before, "Drag to reorder");
        let card = find(&before, "Clip 3 ");
        assert!(clear.y < find(&before, "Clip 1 ").y && (hint.y - clear.y).abs() < 5.0);
        render(
            &mut app,
            vec![
                egui::Event::PointerMoved(card),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    delta: Vec2::new(0.0, -100.0),
                    modifiers: Default::default(),
                },
            ],
        );
        let after = render(&mut app, vec![]);
        assert!(find(&after, "Clip 3 ").y < card.y);
        assert_eq!(find(&after, "Drag to reorder"), hint);
        assert_eq!(find(&after, "Clear all"), clear);
        render(&mut app, vec![egui::Event::PointerMoved(clear)]);
        for pressed in [true, false] {
            render(
                &mut app,
                vec![egui::Event::PointerButton {
                    pos: clear,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                }],
            );
        }
        assert!(app.clips.is_empty() && app.edit_buffers.is_empty());
    }

    #[test]
    fn half_second_edits_follow_the_playhead() {
        let mut app = app(&egui::Context::default());
        app.playing = true;
        app.current_time = 1.23;
        app.adjust_clip_end(0.5);
        assert!(!app.playing);
        assert_eq!(app.current_time, 1.73);
        app.adjust_clip_end(0.5);
        assert_eq!(app.clips.len(), 1);
        assert_eq!(app.current_time, 2.23);
        // Being nearby, outside the previous clip, should create a new one.
        app.current_time = 2.4;
        app.adjust_clip_end(0.5);
        assert_eq!(app.clips.len(), 2);
        app.adjust_clip_end(-0.5);
        assert!((app.clips[1].duration() - MIN_CLIP).abs() < 1e-6);
        assert_eq!(app.current_time, app.clips[1].end);
    }

    #[test]
    fn several_clips_delete_together_and_undo() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        app.auto_count = 6;
        app.auto_cut(false);
        let render = |app: &mut StitcherApp, mut events: Vec<egui::Event>, modifiers| {
            events.insert(0, egui::Event::ModifiersChanged(modifiers));
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1360.0, 860.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.handle_shortcuts_and_drops(ui.ctx());
                    app.render_timeline(ui);
                    app.render_sidebar(ui);
                    app.render_toast(ui.ctx());
                },
            );
            out.textures_delta.clear();
            out
        };
        let find = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().rev().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with(label) => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()).center())
                }
                _ => None,
            })
        };
        let click = |app: &mut StitcherApp, pos, modifiers| {
            render(app, vec![egui::Event::PointerMoved(pos)], modifiers);
            for pressed in [true, false] {
                let button = egui::PointerButton::Primary;
                render(
                    app,
                    vec![egui::Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers,
                    }],
                    modifiers,
                );
            }
            render(app, vec![], egui::Modifiers::NONE)
        };
        let press = |app: &mut StitcherApp, key, modifiers| {
            let event = |pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            };
            render(app, vec![event(true), event(false)], modifiers);
            render(app, vec![], egui::Modifiers::NONE)
        };
        let ids = |app: &StitcherApp| app.clips.iter().map(|c| c.id).collect::<Vec<_>>();
        let picked = |app: &StitcherApp| app.selection.iter().copied().collect::<Vec<_>>();
        let none = egui::Modifiers::NONE;
        let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        let all = ids(&app);
        render(&mut app, vec![], none);
        let out = render(&mut app, vec![], none);
        let card = |label| find(&out, label).unwrap();

        // Clicking a time box with Ctrl held selects its card.
        let second = card("Clip 2  ·");
        let time = app.current_time;
        click(&mut app, second + Vec2::new(0.0, 32.0), ctrl);
        let shown = click(&mut app, card("Clip 4  ·"), ctrl);
        assert_eq!(picked(&app), [all[1], all[3]]);
        assert_eq!(app.current_time, time, "selecting does not jump");
        assert!(find(&shown, "2 selected").is_some());
        click(&mut app, second, ctrl);
        assert_eq!(picked(&app), [all[3]]);
        press(&mut app, egui::Key::Escape, none);
        assert!(app.selection.is_empty());

        // The empty part of a card jumps to its clip. Its controls do not.
        let empty = Vec2::new(130.0, 0.0);
        click(&mut app, card("Clip 4  ·") + empty, none);
        assert_eq!(app.current_time, app.clips[3].start);
        click(&mut app, second + Vec2::new(0.0, 32.0), none);
        assert_eq!(
            app.current_time, app.clips[3].start,
            "typing a time stays put"
        );
        click(&mut app, card("Clip 1  ·") + empty, none);
        assert_eq!(app.current_time, time);
        assert!(app.selection.is_empty());

        // A fast Ctrl+click: every event lands in one frame and Ctrl is already up.
        let quick = |app: &mut StitcherApp, pos| {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            events.extend([true, false].map(|pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: ctrl,
            }));
            render(app, events, none);
            render(app, vec![], none);
        };
        quick(&mut app, second);
        quick(&mut app, card("Clip 4  ·") + Vec2::new(0.0, 32.0));
        quick(&mut app, second + Vec2::new(238.0, 0.0)); // on its trash can
        assert_eq!(app.clips.len(), 6);
        assert_eq!(picked(&app), [all[3]]);
        let strip = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Clip 6" => Some(t.pos),
                _ => None,
            })
            .next()
            .unwrap();
        quick(&mut app, strip + Vec2::splat(4.0));
        assert_eq!(picked(&app), [all[3], all[5]]);
        assert_eq!(app.current_time, time);
        press(&mut app, egui::Key::Escape, none);

        // A plain click is the start of a Shift range.
        click(&mut app, second, none);
        click(&mut app, card("Clip 4  ·"), egui::Modifiers::SHIFT);
        assert_eq!(picked(&app), all[1..4]);
        press(&mut app, egui::Key::Delete, none);
        assert_eq!(ids(&app), [all[0], all[4], all[5]]);
        assert!(app.selection.is_empty());

        // A clip made after the delete survives the undo.
        app.insert_clip(0.0, 1.0);
        let new = app.clips[3].id;
        press(&mut app, egui::Key::Z, ctrl);
        let mut expected = all.clone();
        expected.push(new);
        assert_eq!(ids(&app), expected);
        assert_eq!(app.edit_buffers.len(), 7);

        // The Undo button works and does not click the strip beneath it.
        app.current_time = 0.0;
        app.auto_cut(true);
        assert_eq!(app.clips.len(), 6);
        let time = app.current_time;
        render(&mut app, vec![], none);
        let out = render(&mut app, vec![], none);
        click(&mut app, find(&out, "Undo").unwrap(), none);
        assert_eq!(ids(&app), expected);
        assert_eq!(app.current_time, time);

        // Delete does nothing without a selection, or while typing a time.
        press(&mut app, egui::Key::Delete, none);
        assert_eq!(app.clips.len(), 7);
        app.selection.insert(all[0]);
        click(&mut app, second + Vec2::new(0.0, 32.0), none);
        app.selection.insert(all[0]);
        press(&mut app, egui::Key::Delete, none);
        assert_eq!(app.clips.len(), 7);

        app.delete_clips(|_| true);
        assert!(app.clips.is_empty() && app.selected_clip_id.is_none());
        app.undo_delete();
        assert_eq!(ids(&app), expected);
    }

    #[test]
    fn settings_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new").join("settings.txt");
        let start = || {
            let ctx = egui::Context::default();
            let mut app = StitcherApp::from_context(&ctx);
            app.load_prefs(&ctx, Some(path.clone()));
            (ctx, app)
        };
        let (ctx, mut first) = start();
        first.save_prefs(&ctx);
        assert!(!path.exists(), "nothing to save yet");
        first.settings = ExportSettings {
            width: 320,
            fps: 24,
            loop_mode: LoopMode::PingPong,
            quality: crate::state::QualityPreset::High,
            crop: None,
            speed_pct: 150,
            target_kb: 2500,
            stamp: Some(crate::state::Corner::BottomRight),
            sheet: Some(Sheet { cols: 4, rows: 2 }),
        };
        let expected = first.settings;
        first.custom_size = true;
        (first.cut_length, first.auto_count) = (1.25, 12);
        (first.video_format, first.video_audio) = (Format::Lossless, false);
        ctx.set_theme(Theme::Dark);
        // A crop belongs to one video, so it is not remembered.
        first.settings.crop = Some(crate::state::Crop::full(10, 10));
        first.save_prefs(&ctx);

        let (ctx, mut second) = start();
        assert_eq!(second.settings, expected);
        assert!(second.custom_size && !second.video_audio);
        assert_eq!((second.cut_length, second.auto_count), (1.25, 12));
        assert_eq!(second.video_format, Format::Lossless);
        assert_eq!(
            ctx.options(|o| o.theme_preference),
            egui::ThemePreference::Dark
        );
        // Turning options off is remembered too.
        (second.settings.sheet, second.settings.stamp) = (None, None);
        second.save_prefs(&ctx);
        let (_, third) = start();
        assert_eq!((third.settings.sheet, third.settings.stamp), (None, None));

        std::fs::write(
            &path,
            "fps=0\nwidth=77\nspeed=x\ncut_length=NaN\ncontact_sheet=0x99\nauto_cut_sections=9999\njunk\nold=1\nquality=High\n",
        )
        .unwrap();
        let (_, damaged) = start();
        let defaults = ExportSettings {
            quality: crate::state::QualityPreset::High,
            ..Default::default()
        };
        assert_eq!(damaged.settings, defaults);
        assert_eq!((damaged.cut_length, damaged.auto_count), (0.5, 9));
    }

    #[test]
    fn length_steps_by_half_seconds() {
        for (from, up, to) in [
            (0.5, true, 1.0),
            (1.0, true, 1.5),
            (1.3, true, 1.5),
            (1.3, false, 1.0),
            (1.0, false, 0.5),
            (0.5, false, 0.5),
            (0.2, false, 0.2),
            (0.2, true, 0.5),
        ] {
            assert!((step_length(from, up) - to).abs() < 1e-9, "{from} {up}");
        }
    }

    #[test]
    fn cut_bar_fits_and_drives_every_cut_button() {
        for width in [960.0, 1289.0, 1290.0, 1360.0] {
            let ctx = egui::Context::default();
            let mut app = app(&ctx);
            // The longest labels: an hour-long video and a typed length.
            app.meta.as_mut().unwrap().duration = 7200.0;
            app.current_time = 3700.0;
            app.cut_length = 12.5;
            let render = |app: &mut StitcherApp, events| {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 640.0))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        app.render_sidebar(ui);
                        egui::CentralPanel::default().show(ui, |ui| app.render_stage(ui));
                    },
                );
                out.textures_delta.clear();
                out
            };
            let find = |out: &egui::FullOutput, label: &str| {
                out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(label) => {
                        Some(t.galley.rect.translate(t.pos.to_vec2()))
                    }
                    _ => None,
                })
            };
            let click = |app: &mut StitcherApp, pos| {
                render(app, vec![egui::Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    render(
                        app,
                        vec![egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        }],
                    );
                }
                render(app, vec![]);
                render(app, vec![])
            };
            render(&mut app, vec![]);
            let out = render(&mut app, vec![]);
            let time = find(&out, "1:01:40.0").expect("time is always shown");
            let auto = find(&out, "Auto cut").expect("Auto cut is always shown");
            let sections = find(&out, "sections").unwrap();
            let sidebar = width - 368.0;
            // Two scissors, a separator, the box and arrows sit left of the trim button.
            let trim = find(&out, "−12.5s").unwrap();
            assert!(
                trim.left() - 190.0 > time.right(),
                "{width}: overlaps the time"
            );
            assert!(auto.right() < sections.left());
            if width >= 1290.0 {
                let cut = find(&out, "+12.5s").unwrap();
                assert!(trim.right() < cut.left() && cut.right() < auto.left());
                assert!(sections.right() <= sidebar + 0.5);
            } else {
                assert!(auto.left() > sidebar && sections.right() < width);
            }
            let out = click(&mut app, auto.center());
            assert_eq!(app.clips.len(), 9);
            assert!((app.clips[8].duration() - 12.5).abs() < 1e-9);
            // With clips present the same button asks first.
            let auto = find(&out, "Auto cut").unwrap().center();
            let menu = click(&mut app, auto);
            assert_eq!(app.clips.len(), 9);
            let add = find(&menu, "Keep 9 and add 9").unwrap().center();
            click(&mut app, add);
            assert_eq!(app.clips.len(), 18);
            let menu = click(&mut app, auto);
            let replace = find(&menu, "Replace all 18 with 9").unwrap().center();
            click(&mut app, replace);
            assert_eq!(app.clips.len(), 9);
        }
    }

    #[test]
    fn longer_cuts_start_and_extend_clips() {
        let mut app = app(&egui::Context::default());
        app.current_time = 3.0;
        app.adjust_clip_end(1.0);
        app.adjust_clip_end(2.0);
        assert_eq!(app.clips.len(), 1);
        assert_eq!((app.clips[0].start, app.clips[0].end), (3.0, 6.0));
    }

    #[test]
    fn auto_cut_spreads_equal_clips_and_can_replace_or_add() {
        let mut app = app(&egui::Context::default());
        app.add_clip(1.0, 2.0);
        (app.auto_count, app.cut_length) = (4, 1.0);
        app.auto_cut(true);
        // 12.04s in four shares of 3.01s, with a clip in the middle of each.
        let starts: Vec<_> = app.clips.iter().map(|c| c.start).collect();
        for (start, expected) in starts.iter().zip([1.005, 4.015, 7.025, 10.035]) {
            assert!((start - expected).abs() < 0.0011, "{start}");
        }
        assert!(app.clips.iter().all(|c| (c.duration() - 1.0).abs() < 1e-9));
        assert_eq!(app.edit_buffers.len(), 4);
        assert_eq!(app.selected_clip_id, Some(app.clips[0].id));
        app.auto_cut(false);
        assert_eq!(app.clips.len(), 8);
        // Too much to fit leaves the current clips alone.
        app.auto_count = 13;
        app.auto_cut(true);
        assert_eq!(app.clips.len(), 8);
        assert_eq!(
            app.toast.as_ref().unwrap().0,
            "Only 12 clips of 1.0s fit in this video."
        );
        // The whole video as a single clip is allowed.
        let all = uniform_ranges(12.04, 12.04, 1).unwrap();
        assert_eq!(all, [(0.0, 12.04)]);
    }

    #[test]
    fn grid_is_typed_into_edit_boxes() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        app.add_clip(0.0, 1.0);
        app.settings.sheet = Some(Sheet { cols: 2, rows: 2 });
        app.open_export_popup();
        let render = |app: &mut StitcherApp, events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                    events,
                    ..Default::default()
                },
                |_| app.render_export_modal(&ctx),
            );
            out.textures_delta.clear();
            out
        };
        render(&mut app, vec![]);
        let out = render(&mut app, vec![]);
        let label = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "cols" => Some(t.pos),
                _ => None,
            })
            .expect("cols label");
        let click = |app: &mut StitcherApp, pos| {
            render(app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(
                    app,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    }],
                );
            }
            render(app, vec![]);
        };
        let cols = |app: &StitcherApp| app.settings.sheet.unwrap().cols;
        click(&mut app, label + Vec2::new(-20.0, 6.0));
        // Clicking selects the old number, so typing replaces it.
        render(&mut app, vec![egui::Event::Text("5".into())]);
        assert_eq!(cols(&app), 5);
        render(&mut app, vec![egui::Event::Text("0".into())]);
        assert_eq!(cols(&app), Sheet::MAX_SIDE);
        render(&mut app, vec![egui::Event::Text("x".into())]);
        assert_eq!(cols(&app), Sheet::MAX_SIDE);
        assert_eq!(app.settings.sheet.unwrap().rows, 2);
    }

    #[test]
    fn manually_marked_and_overlapping_clips_can_be_adjusted() {
        let mut app = app(&egui::Context::default());
        assert!(app.add_clip(2.0, 8.0));
        assert!(app.add_clip(4.0, 6.0));
        app.current_time = 4.5;
        app.mode = PreviewMode::Gif;
        app.playing = true;
        app.adjust_clip_end(0.5);
        assert_eq!(app.mode, PreviewMode::Source);
        assert!(!app.playing);
        assert_eq!(app.clips.len(), 2);
        assert_eq!(app.current_time, 6.5);
        assert_eq!(app.clips[0].end, 8.0);
        assert_eq!(app.clips[1].end, 6.5);
        app.adjust_clip_end(-0.5);
        assert_eq!(app.current_time, 6.0);
    }

    #[test]
    fn exact_end_and_rate_limits() {
        let mut app = app(&egui::Context::default());
        app.current_time = 11.7;
        app.adjust_clip_end(0.5);
        app.adjust_clip_end(0.5);
        assert_eq!(app.current_time, 12.04);
        assert_eq!(app.clips.len(), 1);
        app.settings.fps = 1;
        assert_eq!(app.settings.frame_count(&app.clips), 1);
        app.settings.fps = 50;
        assert_eq!(app.settings.frame_count(&app.clips), 17);
        app.settings.speed_pct = 25;
        app.settings.loop_mode = LoopMode::PingPong;
        assert_eq!(
            app.preview_rate(),
            Sampling {
                fps: 30,
                speed_pct: 100
            }
        );
    }

    #[test]
    fn grab_seeker_off_center_without_trimming() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        app.add_clip(4.0, 6.0);
        app.current_time = 6.0;
        app.playing = true;
        let render = |app: &mut StitcherApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                    events,
                    ..Default::default()
                },
                |ui| app.render_timeline(ui),
            );
            output.textures_delta.clear();
            output
        };
        render(&mut app, vec![]);
        let out = render(&mut app, vec![]);
        let pin = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::Shape::LineSegment { points, .. } = &s.shape
                    && (points[1].y - points[0].y - 76.0).abs() < 0.1
                {
                    return Some(points[0]);
                }
                None
            })
            .unwrap();
        let event = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        };
        let start = pin + Vec2::new(14.0, -1.0);
        render(&mut app, vec![egui::Event::PointerMoved(start)]);
        render(&mut app, vec![event(start, true)]);
        assert!(app.pin_grab.is_some() && app.scrubbing && !app.playing);
        assert_eq!(app.current_time, 6.0);
        for dx in [20.0, 21.0] {
            render(
                &mut app,
                vec![egui::Event::PointerMoved(start + Vec2::new(dx, 0.0))],
            );
            assert!((app.current_time - (6.0 + dx as f64 * 12.04 / 944.0)).abs() < 0.001);
        }
        render(&mut app, vec![event(start + Vec2::new(21.0, 0.0), false)]);
        assert!(app.pin_grab.is_none() && !app.scrubbing);
        assert_eq!((app.clips[0].start, app.clips[0].end), (4.0, 6.0));
    }

    #[test]
    fn one_button_press_makes_exactly_one_edit() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let mut render = |events| {
            let mut result = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.render_topbar(ui, &ctx);
                    app.render_timeline(ui);
                    app.render_sidebar(ui);
                    egui::CentralPanel::default().show(ui, |ui| app.render_stage(ui));
                    app.render_export_modal(&ctx);
                },
            );
            result.textures_delta.clear();
            result
        };
        render(vec![]);
        let out = render(vec![]);
        let position = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .find_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape
                        && t.galley.text().starts_with(label)
                    {
                        let pos = t.pos + t.galley.size() * 0.5;
                        assert!(s.clip_rect.contains(pos));
                        return Some(pos);
                    }
                    None
                })
                .unwrap_or_else(|| panic!("{label} missing at minimum window size"))
        };
        let mut click = |pos| {
            render(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }]);
            }
            render(vec![])
        };
        position(&out, concat!("v", env!("CARGO_PKG_VERSION")));
        let ruler = position(&out, "0:06");
        click(Pos2::new(480.0, ruler.y + 55.0));
        let updated = click(position(&out, "+0.5s"));
        let pin = |out: &egui::FullOutput| {
            out.shapes
                .iter()
                .find_map(|shape| {
                    if let egui::Shape::LineSegment { points, .. } = &shape.shape
                        && (points[1].y - points[0].y - 76.0).abs() < 0.1
                    {
                        return Some(points[0].x);
                    }
                    None
                })
                .expect("visible seeker")
        };
        let extended = click(position(&updated, "+0.5s"));
        assert!((pin(&extended) - pin(&updated) - 944.0 * 0.5 / 12.04).abs() < 1.0);
        let trimmed = click(position(&extended, "−0.5s"));
        assert!((pin(&trimmed) - pin(&updated)).abs() < 1.0);
        let modal = click(position(&trimmed, "Create GIF"));
        position(&modal, "GIF settings");
        assert!(!modal.shapes.iter().any(
            |s| matches!(&s.shape,egui::Shape::Text(t) if matches!(t.galley.text(), "Save" | "Save As…"))
        ));
        let assert_no_size = |out: &egui::FullOutput| {
            assert!(
                !out.shapes
                    .iter()
                    .any(|s| matches!(&s.shape,egui::Shape::Text(t)
                if t.galley.text().contains(" MB") || t.galley.text().contains(" KB")))
            );
        };
        assert_no_size(&modal);
        position(&modal, "Choose folder…");
        let close = position(&modal, "Close");
        assert!(modal.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()=="Create GIF" && t.pos.x < close.x)));
        position(&modal, "Frame rate");
        click(position(&modal, "Crop"));
        // Crop controls share the GIF preview area.
        let editor = render(vec![]);
        assert_no_size(&editor);
        position(&editor, "Reset crop");
        let start = Pos2::new(375.0, 320.0);
        let end = Pos2::new(560.0, 415.0);
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        render(vec![egui::Event::PointerMoved(start)]);
        render(vec![pointer(start, true)]);
        render(vec![egui::Event::PointerMoved(end)]);
        let cropped = render(vec![pointer(end, false)]);
        let apply = position(&cropped, "Apply");
        render(vec![egui::Event::PointerMoved(apply)]);
        render(vec![pointer(apply, true)]);
        render(vec![pointer(apply, false)]);
        assert!(app.export_modal.is_some());
        assert!(app.crop_editor.is_none());
        let selected = app.settings.crop.expect("dragged crop was applied");
        assert!(selected.valid(640, 360) && selected.w < 640 && selected.h < 360);
        assert_eq!(app.clips[0].start, 6.0);
        assert_eq!(app.clips.len(), 1);
        assert_eq!(app.current_time, 6.5);
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to the 12s 30 fps test pattern"]
    fn create_review_save_and_close() {
        use std::fs;
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        app.meta.as_mut().unwrap().path =
            PathBuf::from(std::env::var_os("VGS_TEST_VIDEO").unwrap());
        app.add_clip(0.0, 0.5);
        app.add_clip(4.0, 4.5);
        let editor_time = app.current_time;
        app.settings.width = 160;
        app.settings.fps = 10;
        app.settings.crop = Some(crate::state::Crop {
            x: 12,
            y: 6,
            w: 320,
            h: 200,
        });
        app.open_export_popup();
        let render = |app: &mut StitcherApp, events| {
            let mut result = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0))),
                    events,
                    ..Default::default()
                },
                |_| {
                    app.pump_events(&ctx);
                    app.render_export_modal(&ctx);
                },
            );
            result.textures_delta.clear();
            result
        };
        let button = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().find_map(|s| {
                if let egui::Shape::Text(t) = &s.shape
                    && t.galley.text() == label
                {
                    let pos = t.pos + t.galley.size() * 0.5;
                    assert!(s.clip_rect.contains(pos));
                    Some(pos)
                } else {
                    None
                }
            })
        };
        let click = |app: &mut StitcherApp, label: &str| {
            render(app, vec![]);
            let out = render(app, vec![]);
            let pos = button(&out, label).unwrap_or_else(|| panic!("Missing {label}"));
            render(app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(
                    app,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    }],
                );
            }
        };
        let dir = tempfile::tempdir().unwrap();
        app.gif_dir = Some(dir.path().to_path_buf());
        let saved = dir.path().join("kept.gif");
        let mut previous: Option<PathBuf> = None;
        for create_copy in [true, false] {
            click(
                &mut app,
                if create_copy {
                    "Create GIF"
                } else {
                    "Update GIF"
                },
            );
            if let Some(temp) = previous.take() {
                assert!(!temp.exists());
            }
            let start = Instant::now();
            loop {
                let out = render(&mut app, vec![]);
                if let Some(ExportStage::Error(e)) = &app.export_modal {
                    panic!("{e}");
                }
                if button(&out, "Frame 2 / 10").is_some() {
                    let Some(ExportStage::Review(review)) = &app.export_modal else {
                        panic!()
                    };
                    let bytes = fs::metadata(&*review.draft.file).unwrap().len();
                    assert_eq!(review.draft.bytes, bytes);
                    let label = if bytes < 100_000 {
                        format!("GIF size  {:.1} KB", bytes as f64 / 1000.0)
                    } else {
                        format!("GIF size  {:.2} MB", bytes as f64 / 1_000_000.0)
                    };
                    assert!(
                        button(&out, &label).is_some(),
                        "Missing measured size {label}"
                    );
                    for label in [
                        "GIF settings",
                        "GIF preview",
                        "Edit crop",
                        "Save",
                        "Save As…",
                        "Choose folder…",
                        "Close",
                    ] {
                        assert!(button(&out, label).is_some(), "{label} missing");
                    }
                    assert!(button(&out, "Save").unwrap().x < button(&out, "Save As…").unwrap().x);
                    assert!(button(&out, "Save As…").unwrap().x < button(&out, "Close").unwrap().x);
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "GIF did not play"
                );
                std::thread::sleep(Duration::from_millis(8));
            }
            assert_eq!(app.current_time, editor_time);
            assert_eq!(app.mode, PreviewMode::Source);
            let Some(ExportStage::Review(review)) = &app.export_modal else {
                panic!()
            };
            let temp = review.draft.file.to_path_buf();
            let data = fs::read(&temp).unwrap();
            assert!(data.starts_with(b"GIF89a"));
            assert_eq!(data[6..10], [160, 0, 100, 0]);
            if create_copy {
                assert!(!saved.exists());
                review.draft.save(&saved, false).unwrap();
                assert_eq!(fs::read(&saved).unwrap(), data);
                assert!(review.draft.save(&saved, false).is_err());
                assert!(temp.exists());
                click(&mut app, "Save");
                let Some(ExportStage::Review(review)) = &app.export_modal else {
                    panic!()
                };
                let quick = review
                    .saved
                    .clone()
                    .expect("Save should use the selected folder");
                assert_eq!(quick.parent(), Some(dir.path()));
                let filename = quick.file_stem().unwrap().to_string_lossy();
                let source = app
                    .meta
                    .as_ref()
                    .unwrap()
                    .path
                    .file_stem()
                    .unwrap()
                    .to_string_lossy();
                let stamp = filename.strip_prefix(&format!("{source}_")).unwrap();
                chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d_%H-%M-%S").unwrap();
                assert_eq!(fs::read(&quick).unwrap(), data);
                click(&mut app, "Save");
                let Some(ExportStage::Review(review)) = &app.export_modal else {
                    panic!()
                };
                assert_ne!(review.saved.as_ref(), Some(&quick));
                assert_eq!(fs::read(&quick).unwrap(), data);
                click(&mut app, "Once");
                assert_eq!(app.settings.loop_mode, LoopMode::Once);
                let changed = render(&mut app, vec![]);
                assert!(
                    button(&changed, "Save").is_none() && button(&changed, "Save As…").is_none()
                );
                assert!(
                    button(&changed, "Update GIF").unwrap().x
                        < button(&changed, "Close").unwrap().x
                );
                assert!(temp.exists());
                previous = Some(temp);
            } else {
                click(&mut app, "Close");
                assert!(app.export_modal.is_none());
                assert!(!temp.exists());
            }
            assert!(saved.exists());
        }
    }
}
