use eframe::egui::Color32;

/// Semantic clip colors used only to distinguish marked clips across the timeline,
/// sidebar cards, and stitched output bar. All chrome uses stock `egui` visuals.
pub const CLIP_COLORS: [Color32; 8] = [
    Color32::from_rgb(0x38, 0xbd, 0xf8), // sky
    Color32::from_rgb(0xff, 0x6b, 0x4a), // coral
    Color32::from_rgb(0xa7, 0x8b, 0xfa), // violet
    Color32::from_rgb(0x34, 0xd3, 0x99), // emerald
    Color32::from_rgb(0xfb, 0xbf, 0x24), // amber
    Color32::from_rgb(0xf4, 0x72, 0xb6), // pink
    Color32::from_rgb(0x60, 0xa5, 0xfa), // blue
    Color32::from_rgb(0xfb, 0x92, 0x3c), // orange
];

pub fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: u64,
    pub start: f64,
    pub end: f64,
    pub color: Color32,
}

impl Clip {
    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipRange {
    pub id: u64,
    pub start_us: i64,
    pub end_us: i64,
}

impl ClipRange {
    pub fn from_clip(c: &Clip) -> Self {
        Self {
            id: c.id,
            start_us: (c.start * 1_000_000.0).round() as i64,
            end_us: (c.end * 1_000_000.0).round() as i64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Source,
    Gif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopMode {
    Forever,
    PingPong,
    Once,
}

impl LoopMode {
    pub fn label(self) -> &'static str {
        match self {
            LoopMode::Forever => "Forever",
            LoopMode::PingPong => "Ping-Pong",
            LoopMode::Once => "Once",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityPreset {
    Compact,
    Balanced,
    High,
}

impl QualityPreset {
    pub fn label(self) -> &'static str {
        match self {
            QualityPreset::Compact => "Compact",
            QualityPreset::Balanced => "Balanced",
            QualityPreset::High => "High",
        }
    }

    pub fn max_colors(self) -> u16 {
        match self {
            QualityPreset::Compact => 96,
            QualityPreset::Balanced => 192,
            QualityPreset::High => 256,
        }
    }

    pub fn dither_args(self) -> &'static str {
        match self {
            QualityPreset::Compact => "dither=none",
            QualityPreset::Balanced => "dither=bayer:bayer_scale=3",
            QualityPreset::High => "dither=sierra2_4a",
        }
    }

    pub fn stats_mode(self) -> &'static str {
        match self {
            QualityPreset::Compact => "diff",
            QualityPreset::Balanced => "full",
            QualityPreset::High => "full",
        }
    }

    /// Measured relative to Balanced on real 1080p film footage (palettegen/paletteuse):
    /// Compact 2.50 MB, Balanced 3.49 MB, High 3.84 MB at 640x266 10fps 3s.
    pub fn size_factor(self) -> f64 {
        match self {
            QualityPreset::Compact => 0.71,
            QualityPreset::Balanced => 1.0,
            QualityPreset::High => 1.12,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSettings {
    /// Target width in pixels; `0` means original video width.
    pub width: u32,
    pub fps: u32,
    pub loop_mode: LoopMode,
    pub quality: QualityPreset,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            width: 640,
            fps: 15,
            loop_mode: LoopMode::Forever,
            quality: QualityPreset::Balanced,
        }
    }
}

impl ExportSettings {
    pub fn resolved_dims(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        if src_w == 0 || src_h == 0 {
            let w = if self.width == 0 { 640 } else { self.width };
            return (w, (w * 9 / 16).max(2));
        }
        let target_w = if self.width == 0 {
            src_w
        } else {
            self.width.min(src_w)
        };
        let target_w = (target_w / 2 * 2).max(2);
        let raw_h = ((target_w as f64) * (src_h as f64) / (src_w as f64)).round() as u32;
        let target_h = (raw_h / 2 * 2).max(2);
        (target_w, target_h)
    }

    /// Returns `(width, height, total_frames, est_mb)` calibrated against real
    /// live-action movie exports (~0.58 bytes/pixel/frame for Balanced).
    pub fn estimate(&self, clips: &[Clip], src_w: u32, src_h: u32) -> (u32, u32, u64, f64) {
        let total = total_clip_duration(clips);
        let (w, h) = self.resolved_dims(src_w, src_h);
        let loop_factor = if self.loop_mode == LoopMode::PingPong {
            2.0
        } else {
            1.0
        };
        let frames = (total * self.fps as f64 * loop_factor).round() as u64;
        if total <= 0.0 || frames == 0 {
            return (w, h, 0, 0.0);
        }
        const BYTES_PER_PIXEL_FRAME_BALANCED: f64 = 0.58;
        let est_bytes = (frames as f64)
            * (w as f64)
            * (h as f64)
            * BYTES_PER_PIXEL_FRAME_BALANCED
            * self.quality.size_factor();
        let mb = est_bytes / (1024.0 * 1024.0);
        (w, h, frames, mb)
    }
}

pub fn total_clip_duration(clips: &[Clip]) -> f64 {
    clips.iter().map(|c| c.duration()).sum()
}

pub fn find_clip_at_time(clips: &[Clip], t: f64) -> Option<(usize, &Clip)> {
    clips
        .iter()
        .enumerate()
        .find(|(_, c)| t >= c.start - 0.001 && t <= c.end + 0.001)
}

pub fn map_gif_time_to_source(clips: &[Clip], gif_time: f64) -> Option<(usize, &Clip, f64)> {
    if clips.is_empty() {
        return None;
    }
    let mut acc = 0.0;
    for (i, c) in clips.iter().enumerate() {
        let len = c.duration();
        if gif_time <= acc + len || i == clips.len() - 1 {
            let offset = (gif_time - acc).clamp(0.0, len);
            return Some((i, c, c.start + offset));
        }
        acc += len;
    }
    None
}

pub fn fmt_time(sec: f64) -> String {
    let clamped = sec.max(0.0);
    let total_tenths = (clamped * 10.0).round() as u64;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let s = total_secs % 60;
    let m = (total_secs / 60) % 60;
    let h = total_secs / 3600;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{tenths}")
    } else {
        format!("{m:02}:{s:02}.{tenths}")
    }
}

pub fn fmt_ruler(sec: f64) -> String {
    let total_secs = sec.max(0.0).floor() as u64;
    let s = total_secs % 60;
    let m = (total_secs / 60) % 60;
    let h = total_secs / 3600;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn parse_time_input(raw: &str) -> Option<f64> {
    let cleaned = raw.trim().trim_end_matches(['s', 'S']).trim();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.contains(':') {
        let parts: Vec<&str> = cleaned.split(':').collect();
        match parts.len() {
            2 => {
                let m: f64 = parts[0].trim().parse().ok()?;
                let s: f64 = parts[1].trim().parse().ok()?;
                if m < 0.0 || s < 0.0 {
                    return None;
                }
                Some(m * 60.0 + s)
            }
            3 => {
                let h: f64 = parts[0].trim().parse().ok()?;
                let m: f64 = parts[1].trim().parse().ok()?;
                let s: f64 = parts[2].trim().parse().ok()?;
                if h < 0.0 || m < 0.0 || s < 0.0 {
                    return None;
                }
                Some(h * 3600.0 + m * 60.0 + s)
            }
            _ => None,
        }
    } else {
        let v: f64 = cleaned.parse().ok()?;
        if v.is_finite() { Some(v) } else { None }
    }
}
