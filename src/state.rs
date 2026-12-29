use eframe::egui::Color32;

/// Semantic clip colors used only to distinguish marked clips across the timeline,
/// sidebar cards, and stitched output bar.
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

pub const MIN_CLIP: f64 = 0.2;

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
    pub fn output_frames(self, forward: u64) -> u64 {
        if self == Self::PingPong {
            forward + forward.saturating_sub(2)
        } else {
            forward
        }
    }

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

pub const GIF_MAX_FPS: u32 = 50;
pub const SPEEDS: [u32; 9] = [25, 50, 75, 100, 125, 150, 200, 300, 400];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sampling {
    pub fps: u32,
    pub speed_pct: u32,
}

impl Sampling {
    /// Source seconds between two output frames.
    pub fn step(self) -> f64 {
        self.speed_pct as f64 / (100.0 * self.fps as f64)
    }

    /// Carry fractional frames across cuts so e.g. two 0.5s cuts at 13 fps
    /// produce 7 + 6 frames. Every cut must remain visible for at least one.
    pub fn counts(self, clips: impl IntoIterator<Item = ClipRange>) -> impl Iterator<Item = u64> {
        let divisor = self.speed_pct as u64 * 10_000;
        let mut remainder = divisor / 2;
        clips.into_iter().map(move |clip| {
            let micros = (clip.end_us - clip.start_us).max(0) as u64;
            let scaled = (micros * self.fps as u64).max(divisor) + remainder;
            remainder = scaled % divisor;
            scaled / divisor
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Crop {
    pub fn full(w: u32, h: u32) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    pub fn valid(self, width: u32, height: u32) -> bool {
        self.w >= 2
            && self.h >= 2
            && self.w <= width
            && self.h <= height
            && self.x <= width - self.w
            && self.y <= height - self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Self; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }

    pub fn is_left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top left",
            Self::TopRight => "Top right",
            Self::BottomLeft => "Bottom left",
            Self::BottomRight => "Bottom right",
        }
    }
}

/// Plays every clip at once in a grid, filled row by row in clip order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sheet {
    pub cols: u32,
    pub rows: u32,
}

impl Sheet {
    pub const MAX_SIDE: u32 = 10;

    /// The squarest grid that holds every clip.
    pub fn for_clips(count: usize) -> Self {
        let n = (count as u32).clamp(1, Self::MAX_SIDE * Self::MAX_SIDE);
        let cols = (n as f64).sqrt().ceil() as u32;
        Self {
            cols,
            rows: n.div_ceil(cols),
        }
    }

    pub fn cells(self) -> usize {
        (self.cols * self.rows) as usize
    }

    /// Pixels between neighbouring cells.
    pub fn gap(self, width: u32) -> u32 {
        (width / 240).clamp(1, 8)
    }

    /// Cell size for a requested sheet width and source aspect ratio.
    pub fn cell_dims(self, width: u32, area: Crop) -> (u32, u32) {
        let w = (width.saturating_sub(self.gap(width) * (self.cols - 1)) / self.cols).max(2);
        let h = (w as f64 * area.h as f64 / area.w.max(1) as f64).round() as u32;
        (w, h.max(2))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSettings {
    /// Target width in pixels; `0` means original video width.
    pub width: u32,
    pub fps: u32,
    pub loop_mode: LoopMode,
    pub quality: QualityPreset,
    pub crop: Option<Crop>,
    pub speed_pct: u32,
    /// Decimal kilobytes. Zero leaves the output unrestricted.
    pub target_kb: u32,
    /// Corner for the running source time, or `None` to leave it off.
    pub stamp: Option<Corner>,
    /// Play the clips side by side instead of one after another.
    pub sheet: Option<Sheet>,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            width: 640,
            fps: 15,
            loop_mode: LoopMode::Forever,
            quality: QualityPreset::Balanced,
            crop: None,
            speed_pct: 100,
            target_kb: 0,
            stamp: None,
            sheet: None,
        }
    }
}

impl ExportSettings {
    pub fn sampling(self) -> Sampling {
        Sampling {
            fps: self.fps.clamp(1, GIF_MAX_FPS),
            speed_pct: self.speed_pct.clamp(25, 400),
        }
    }

    pub fn speed(self) -> f64 {
        self.sampling().speed_pct as f64 / 100.0
    }

    pub fn area(&self, src_w: u32, src_h: u32) -> Crop {
        self.crop.unwrap_or(Crop::full(src_w, src_h))
    }

    /// A sheet may be wider than the source, as long as its cells are not.
    pub fn sheet_width(&self, area: Crop) -> u32 {
        let cols = self.sheet.map_or(1, |s| s.cols);
        if self.width == 0 {
            area.w
        } else {
            self.width.min(area.w * cols)
        }
    }

    /// Output frames before any ping-pong return leg.
    pub fn forward_frames(&self, clips: &[ClipRange]) -> u64 {
        let rate = self.sampling();
        match self.sheet {
            // Cells run in parallel. Time each on its own so equal clips stay in step.
            Some(sheet) => clips
                .iter()
                .take(sheet.cells())
                .flat_map(|&c| rate.counts([c]))
                .max()
                .unwrap_or(0),
            None => rate.counts(clips.iter().copied()).sum(),
        }
    }

    pub fn resolved_dims(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let area = self.area(src_w, src_h);
        if let Some(sheet) = self.sheet {
            let width = self.sheet_width(area);
            let gap = sheet.gap(width);
            let (w, h) = sheet.cell_dims(width, area);
            return (
                w * sheet.cols + gap * (sheet.cols - 1),
                h * sheet.rows + gap * (sheet.rows - 1),
            );
        }
        let w = if self.width == 0 {
            area.w
        } else {
            self.width.min(area.w)
        }
        .max(2);
        let h = (w as f64 * area.h as f64 / area.w.max(1) as f64).round() as u32;
        (w, h.max(2))
    }

    pub fn frame_count(&self, clips: &[Clip]) -> u64 {
        let ranges: Vec<_> = clips.iter().map(ClipRange::from_clip).collect();
        self.loop_mode.output_frames(self.forward_frames(&ranges))
    }
}

pub fn total_clip_duration(clips: &[Clip]) -> f64 {
    clips.iter().fold(0.0, |total, c| total + c.duration())
}

/// Prefer the selected clip when cuts overlap or share an endpoint.
pub fn clip_at(clips: &[Clip], t: f64, selected: Option<u64>) -> Option<usize> {
    clips
        .iter()
        .enumerate()
        .filter(|(_, c)| t >= c.start - 1e-6 && t <= c.end + 1e-6)
        .min_by_key(|(_, c)| (Some(c.id) != selected, t >= c.end))
        .map(|(i, _)| i)
}

pub const MAX_AUTO_CLIPS: u32 = 100;

/// Equal clips spread evenly over the video, each centered in its own share.
/// This keeps them clear of the very first and last frames.
pub fn uniform_ranges(duration: f64, length: f64, count: u32) -> Result<Vec<(f64, f64)>, String> {
    if count == 0 || length < MIN_CLIP - 1e-6 {
        return Err(format!("Use at least 1 clip of {MIN_CLIP}s."));
    }
    let share = duration / count as f64;
    if length > share + 1e-9 {
        let fit = (duration / length + 1e-9).floor() as u64;
        return Err(format!(
            "Only {fit} clips of {} fit in this video.",
            edit_time(length)
        ));
    }
    Ok((0..count)
        .map(|i| {
            let start = (i as f64 + 0.5) * share - length / 2.0;
            // Whole milliseconds match what the clip's edit boxes show.
            let start = ((start * 1000.0).round() / 1000.0).clamp(0.0, duration - length);
            (start, start + length)
        })
        .collect())
}

/// The next half second up or down. A smaller typed value stays put going down.
pub fn step_length(length: f64, up: bool) -> f64 {
    if up {
        ((length + 1e-6) / 0.5).floor() * 0.5 + 0.5
    } else {
        (((length - 1e-6) / 0.5).ceil() * 0.5 - 0.5).max(length.min(0.5))
    }
}

/// Move the end of a clip by `delta` seconds, or start a new one at the playhead.
pub fn adjusted_range(
    clip: Option<&Clip>,
    playhead: f64,
    duration: f64,
    delta: f64,
) -> Result<(f64, f64), &'static str> {
    let start = clip.map_or(playhead, |c| c.start);
    let end = clip.map_or(playhead, |c| c.end);
    let next = if delta > 0.0 {
        (end + delta).min(duration)
    } else {
        if clip.is_none() {
            return Err("Move the playhead into a clip to shorten it");
        }
        (end + delta).max(start + MIN_CLIP).min(end)
    };
    if next - start < MIN_CLIP - 1e-6 {
        return Err("Less than 0.2s of video left");
    }
    Ok((start, next))
}

pub fn map_gif_time_to_source(clips: &[Clip], gif_time: f64) -> Option<(usize, &Clip, f64)> {
    if clips.is_empty() {
        return None;
    }
    let mut acc = 0.0;
    for (i, c) in clips.iter().enumerate() {
        let len = c.duration();
        if gif_time < acc + len - 1e-9 || i == clips.len() - 1 {
            let offset = (gif_time - acc).clamp(0.0, len);
            return Some((i, c, c.start + offset));
        }
        acc += len;
    }
    None
}

pub fn edit_time(sec: f64) -> String {
    let mut value = format!("{sec:.3}");
    while value.ends_with('0') && !value.ends_with(".0") {
        value.pop();
    }
    format!("{value}s")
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
