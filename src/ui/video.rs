use super::{StitcherApp, primary_button, save::save_last_export_dir};
use crate::media::video::{Format, Job};
use crate::state::total_clip_duration;
use eframe::egui;
use std::path::PathBuf;
use std::time::Duration;

pub(super) struct Dialog {
    format: Format,
    audio: bool,
    job: Option<Job>,
    error: Option<String>,
    saved: Option<PathBuf>,
}

impl StitcherApp {
    pub(super) fn open_video_export(&mut self) {
        if self.playing {
            self.toggle_play();
        }
        self.video_dialog = Some(Dialog {
            format: self.video_format,
            audio: self.video_audio,
            job: None,
            error: None,
            saved: None,
        });
    }

    pub(super) fn render_video_export(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.video_dialog.take() else {
            return;
        };
        let Some(meta) = self.meta.as_ref() else {
            return;
        };
        if let Some(job) = &mut state.job {
            match job.poll() {
                Ok(true) => {
                    if let Some(parent) = job.output.parent() {
                        self.last_export_dir = Some(parent.to_owned());
                        save_last_export_dir(parent);
                    }
                    state.saved = Some(job.output.clone());
                    state.job = None;
                }
                Ok(false) => ctx.request_repaint_after(Duration::from_millis(80)),
                Err(err) => {
                    state.error = Some(err);
                    state.job = None;
                }
            }
        }
        let mut close = false;
        let mut save = false;
        let response = egui::Modal::new(egui::Id::unique("video-export")).show(ctx, |ui| {
            ui.set_width(454.0);
            ui.heading("Save stitched video");
            ui.monospace(format!(
                "{} clips   ·   {:.2}s   ·   {}×{}   ·   {:.3} fps",
                self.clips.len(),
                total_clip_duration(&self.clips),
                meta.width,
                meta.height,
                meta.fps
            ));
            ui.separator();
            if let Some(path) = &state.saved {
                ui.strong("Video saved");
                ui.label(path.display().to_string());
                ui.horizontal(|ui| {
                    if let Some(dir) = path.parent()
                        && ui.button("Open folder").clicked()
                    {
                        super::save::open_folder(dir);
                    }
                    close = ui.button("Done").clicked();
                });
            } else if state.job.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Encoding clips in sequence…");
                    close = ui.button("Cancel").clicked();
                });
            } else {
                ui.radio_value(&mut state.format, Format::Mp4, "MP4   ·   High quality");
                ui.weak("H.264 video and AAC audio for everyday playback.");
                ui.add_space(4.0);
                ui.radio_value(
                    &mut state.format,
                    Format::Lossless,
                    "MKV   ·   Lossless video",
                );
                ui.weak("FFV1 video and FLAC audio. Expect larger files.");
                ui.separator();
                ui.checkbox(&mut state.audio, "Include audio when available");
                if let Some(e) = &state.error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    save = ui.add(primary_button("Save video…")).clicked();
                    close = ui.button("Cancel").clicked();
                });
            }
        });
        (self.video_format, self.video_audio) = (state.format, state.audio);
        if close || (state.job.is_none() && response.should_close()) {
            return;
        }
        if save {
            let ext = state.format.extension();
            let stem = meta.path.file_stem().unwrap_or_default().to_string_lossy();
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save stitched video")
                .set_file_name(format!("{stem}_clips.{ext}"))
                .add_filter(ext.to_uppercase(), &[ext]);
            if let Some(dir) = self
                .last_export_dir
                .as_deref()
                .filter(|p| p.is_dir())
                .or_else(|| meta.path.parent())
            {
                dialog = dialog.set_directory(dir);
            }
            if let Some(mut output) = dialog.save_file() {
                let explicit = output
                    .extension()
                    .is_some_and(|v| v.eq_ignore_ascii_case(ext));
                if !explicit {
                    output.as_mut_os_string().push(format!(".{ext}"));
                }
                let replace = explicit && output.exists();
                match Job::start(
                    &meta.path,
                    &self.clip_ranges(),
                    state.format,
                    state.audio,
                    output,
                    replace,
                ) {
                    Ok(job) => {
                        state.job = Some(job);
                        state.error = None;
                    }
                    Err(e) => state.error = Some(e),
                }
                ctx.request_repaint();
            }
        }
        self.video_dialog = Some(state);
    }
}
