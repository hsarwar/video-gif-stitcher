//! Remembers the user's choices between runs in a small `key=value` file.
//! Unknown keys and invalid values are skipped, so a damaged file is harmless.

use super::{MAX_CUT_LENGTH, StitcherApp, save, theme};
use crate::media::video::Format;
use crate::state::{Corner, GIF_MAX_FPS, LoopMode, MAX_AUTO_CLIPS, MIN_CLIP, QualityPreset, Sheet};
use eframe::egui::{self, ThemePreference};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) const WIDTHS: [u32; 10] = [0, 240, 320, 480, 640, 720, 960, 1280, 1600, 1920];
const LOOPS: [LoopMode; 3] = [LoopMode::Forever, LoopMode::PingPong, LoopMode::Once];
const QUALITIES: [QualityPreset; 3] = [
    QualityPreset::Compact,
    QualityPreset::Balanced,
    QualityPreset::High,
];
const THEMES: [(ThemePreference, &str); 3] = [
    (ThemePreference::System, "system"),
    (ThemePreference::Light, "light"),
    (ThemePreference::Dark, "dark"),
];
const FORMATS: [Format; 2] = [Format::Mp4, Format::Lossless];

#[derive(Default)]
pub(super) struct Store {
    /// `None` keeps settings for this session only.
    path: Option<PathBuf>,
    saved: String,
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("No settings folder"))?;
    std::fs::create_dir_all(dir)?;
    // Swap the finished file in, so a crash cannot leave half of one.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

impl StitcherApp {
    pub(super) fn restore_prefs(&mut self, ctx: &egui::Context) {
        self.load_prefs(ctx, save::config_path("settings.txt"));
    }

    pub(super) fn load_prefs(&mut self, ctx: &egui::Context, path: Option<PathBuf>) {
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
                self.apply_pref(ctx, key.trim(), value.trim());
            }
        }
        self.prefs = Store {
            path,
            saved: self.prefs_text(ctx),
        };
    }

    /// Save once a change is finished, not on every step of a slider drag.
    pub(super) fn save_prefs(&mut self, ctx: &egui::Context) {
        if self.prefs.path.is_none() || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let text = self.prefs_text(ctx);
        if text == self.prefs.saved {
            return;
        }
        if let Some(path) = &self.prefs.path
            && write(path, &text).is_err()
        {
            self.prefs.path = None;
            self.show_toast("Settings could not be saved, so they last for this session only");
        }
        self.prefs.saved = text;
    }

    fn prefs_text(&self, ctx: &egui::Context) -> String {
        let s = &self.settings;
        let theme = ctx.options(|o| o.theme_preference);
        let theme = THEMES.iter().find(|(t, _)| *t == theme).map_or("", |t| t.1);
        let sheet = s
            .sheet
            .map_or("off".into(), |g| format!("{}x{}", g.cols, g.rows));
        [
            ("width", s.width.to_string()),
            ("fps", s.fps.to_string()),
            ("speed", s.speed_pct.to_string()),
            ("loop", s.loop_mode.label().into()),
            ("quality", s.quality.label().into()),
            ("size_limit_kb", s.target_kb.to_string()),
            ("size_limit_custom", self.custom_size.to_string()),
            ("timestamp", s.stamp.map_or("Off", Corner::label).into()),
            ("contact_sheet", sheet),
            ("cut_length", self.cut_length.to_string()),
            ("auto_cut_sections", self.auto_count.to_string()),
            ("video_format", self.video_format.extension().into()),
            ("video_audio", self.video_audio.to_string()),
            ("theme", theme.into()),
        ]
        .iter()
        .map(|(key, value)| format!("{key}={value}\n"))
        .collect()
    }

    fn apply_pref(&mut self, ctx: &egui::Context, key: &str, value: &str) {
        fn set<T>(slot: &mut T, value: Option<T>) {
            if let Some(value) = value {
                *slot = value;
            }
        }
        let number = |range: std::ops::RangeInclusive<u32>| {
            value.parse::<u32>().ok().filter(|n| range.contains(n))
        };
        let s = &mut self.settings;
        match key {
            "width" => set(
                &mut s.width,
                number(0..=1920).filter(|w| WIDTHS.contains(w)),
            ),
            "fps" => set(&mut s.fps, number(1..=GIF_MAX_FPS)),
            "speed" => set(&mut s.speed_pct, number(25..=400)),
            "loop" => set(
                &mut s.loop_mode,
                LOOPS.into_iter().find(|m| m.label() == value),
            ),
            "quality" => set(
                &mut s.quality,
                QUALITIES.into_iter().find(|q| q.label() == value),
            ),
            "size_limit_kb" => set(&mut s.target_kb, number(0..=1_000_000)),
            "size_limit_custom" => set(&mut self.custom_size, value.parse().ok()),
            "timestamp" => s.stamp = Corner::ALL.into_iter().find(|c| c.label() == value),
            "contact_sheet" => {
                s.sheet = value.split_once('x').and_then(|(cols, rows)| {
                    let side =
                        |v: &str| v.parse().ok().filter(|n| (1..=Sheet::MAX_SIDE).contains(n));
                    Some(Sheet {
                        cols: side(cols)?,
                        rows: side(rows)?,
                    })
                });
            }
            "cut_length" => set(
                &mut self.cut_length,
                value
                    .parse()
                    .ok()
                    .filter(|n| (MIN_CLIP..=MAX_CUT_LENGTH).contains(n)),
            ),
            "auto_cut_sections" => set(&mut self.auto_count, number(1..=MAX_AUTO_CLIPS)),
            "video_format" => set(
                &mut self.video_format,
                FORMATS.into_iter().find(|f| f.extension() == value),
            ),
            "video_audio" => set(&mut self.video_audio, value.parse().ok()),
            "theme" => {
                if let Some((theme, _)) = THEMES.iter().find(|(_, name)| *name == value) {
                    theme::choose(ctx, *theme);
                }
            }
            _ => {}
        }
    }
}
