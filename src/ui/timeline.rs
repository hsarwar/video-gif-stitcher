use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Panel, Pos2, Rect,
    ScrollArea, Sense, Stroke, StrokeKind, Vec2,
};

use super::StitcherApp;
use super::edits::click_modifiers;
use crate::state::{
    Clip, MIN_CLIP, clip_at, edit_time, fmt_ruler, fmt_time, total_clip_duration, with_alpha,
};

/// Text on top of a clip color.
const ON_CLIP: Color32 = Color32::from_rgb(0x0e, 0x10, 0x15);
const VIEW_HEIGHT: f32 = 126.0;

/// Zoom in until about five seconds fill the window, at least 16×.
fn max_zoom(duration: f64) -> f32 {
    (duration / 5.0).clamp(16.0, 1000.0) as f32
}

/// Where the scrolled track sits on screen, and how time maps onto it.
#[derive(Clone, Copy)]
struct Track {
    ruler: Rect,
    rect: Rect,
    duration: f64,
}

impl Track {
    fn new(area: Rect, duration: f64) -> Self {
        let ruler = Rect::from_min_size(area.min, Vec2::new(area.width(), 18.0));
        // Clip labels and the playhead handle sit between the ruler and the track.
        let top = Pos2::new(area.left(), ruler.bottom() + 38.0);
        Self {
            ruler,
            rect: Rect::from_min_size(top, Vec2::new(area.width(), 60.0)),
            duration,
        }
    }

    fn x(&self, time: f64) -> f32 {
        self.rect.left() + (time / self.duration).clamp(0.0, 1.0) as f32 * self.rect.width()
    }

    fn time(&self, x: f32) -> f64 {
        ((x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0) as f64 * self.duration
    }

    fn head_y(&self) -> f32 {
        self.rect.top() - 9.0
    }

    /// The playhead's handle stays whole at both ends of the track.
    fn handle_x(&self, x: f32) -> f32 {
        x.clamp(self.rect.left() + 10.0, self.rect.right() - 10.0)
    }
}

struct Pointer {
    pos: Option<Pos2>,
    /// Pressed this frame, unless a dialog is open.
    pressed: bool,
    held: bool,
    released: bool,
}

/// What lies under a press on the track.
#[derive(Default)]
struct Hit {
    trim: Option<(u64, bool)>, // (clip_id, is_start_edge)
    clip: Option<u64>,
}

impl StitcherApp {
    pub fn render_timeline(&mut self, ui: &mut egui::Ui) {
        let duration = self.meta.as_ref().map_or(0.0, |m| m.duration);
        Panel::bottom("timeline")
            .exact_size(246.0)
            .resizable(false)
            .show(ui, |ui| {
                let old_zoom = self.zoom;
                self.timeline_header(ui, duration);
                ui.add_space(4.0);

                let scroll = self.zoom_and_follow(ui, duration, old_zoom);
                let track_w = ui.available_width() * self.zoom;
                let mut clicked = None;
                let shown = scroll.auto_shrink([false, true]).show(ui, |ui| {
                    let size = Vec2::new(track_w, VIEW_HEIGHT);
                    let (area, _) = ui.allocate_exact_size(size, Sense::hover());
                    clicked = self.show_track(ui, Track::new(area, duration));
                });
                self.timeline_offset = shown.state.clamped_offset().x;

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                if let Some(id) = self.show_clip_order(ui).or(clicked) {
                    let modifiers = click_modifiers(ui);
                    self.click_clip(id, modifiers);
                }
            });
    }

    fn timeline_header(&mut self, ui: &mut egui::Ui, duration: f64) {
        let has_video = duration > 0.0;
        ui.horizontal(|ui| {
            ui.strong("Source timeline");
            if has_video {
                ui.weak("Click to seek  ·  Drag clip edges to trim  ·  Scroll to zoom");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(self.zoom > 1.0, egui::Button::new("Fit video"))
                    .on_hover_text("Show the entire source timeline")
                    .clicked()
                {
                    self.zoom = 1.0;
                }
                let can_zoom = has_video && self.zoom < max_zoom(duration);
                if ui
                    .add_enabled(can_zoom, egui::Button::new("+"))
                    .on_hover_text("Expand the time scale around the playhead for finer trimming")
                    .clicked()
                {
                    self.zoom = (self.zoom * 2.0).min(max_zoom(duration));
                }
                ui.monospace(if self.zoom < 9.95 && self.zoom.fract() > 0.05 {
                    format!("{:.1}×", self.zoom)
                } else {
                    format!("{:.0}×", self.zoom)
                });
                if ui
                    .add_enabled(self.zoom > 1.0, egui::Button::new("−"))
                    .on_hover_text("Show more time on the timeline")
                    .clicked()
                {
                    self.zoom = (self.zoom / 2.0).max(1.0);
                }
                ui.label("Timeline zoom").on_hover_text(
                    "Scroll over the timeline to zoom at the pointer. Shift + scroll moves sideways.",
                );
            });
        });
    }

    /// Zoom with the wheel at the pointer, and keep a moved playhead in view.
    fn zoom_and_follow(&mut self, ui: &egui::Ui, duration: f64, old_zoom: f32) -> ScrollArea {
        let scroll = ScrollArea::horizontal();
        if duration <= 0.0 {
            return scroll;
        }
        let width = ui.available_width();
        let view = Rect::from_min_size(ui.cursor().min, Vec2::new(width, VIEW_HEIGHT));
        if !self.modal_open()
            && ui.rect_contains_pointer(view)
            && let Some(p) = ui.input(|i| i.pointer.hover_pos())
        {
            let factor = ui.input(|i| i.zoom_delta() * (i.smooth_scroll_delta().y / 160.0).exp());
            let zoom = (self.zoom * factor).clamp(1.0, max_zoom(duration));
            if zoom != self.zoom {
                // Keep the moment under the pointer in place.
                let x = p.x - view.left();
                let at = (self.timeline_offset + x) / self.zoom;
                self.zoom = zoom;
                return scroll
                    .horizontal_scroll_offset((at * zoom - x).clamp(0.0, width * (zoom - 1.0)));
            }
        }
        let zoomed = old_zoom != self.zoom;
        if zoomed || self.follow_playhead {
            self.follow_playhead = false;
            let track_w = width * self.zoom;
            let x = (self.current_time / duration) as f32 * track_w;
            let local = x - self.timeline_offset;
            // A small adjustment must visibly move the pin, not slide
            // the whole timeline underneath a centered playhead.
            if zoomed || local < 16.0 || local > width - 16.0 {
                return scroll
                    .horizontal_scroll_offset((x - width / 2.0).clamp(0.0, track_w - width));
            }
        }
        scroll
    }

    /// Draws the track and handles the pointer. Returns a clip whose label was clicked.
    fn show_track(&mut self, ui: &mut egui::Ui, track: Track) -> Option<u64> {
        let has_video = track.duration > 0.0;
        let radius = CornerRadius::same(4);
        let background = ui.visuals().extreme_bg_color;
        let border = ui.visuals().widgets.noninteractive.bg_stroke;
        if has_video {
            paint_ruler(ui, track, self.zoom);
        }
        ui.painter().rect_filled(track.rect, radius, background);
        if has_video {
            let source = self.fit_source_frame(track.rect);
            let aspect = source.width() / source.height();
            self.filmstrip.paint(ui, track.rect, track.duration, aspect);
        }
        ui.painter()
            .rect_stroke(track.rect, radius, border, StrokeKind::Inside);

        let modal = self.modal_open();
        let pointer = ui.input(|i| Pointer {
            pos: i.pointer.interact_pos(),
            pressed: !modal && i.pointer.primary_pressed(),
            held: i.pointer.primary_down(),
            released: i.pointer.any_released(),
        });
        let mut clicked = None;
        if has_video {
            if let Some(start) = self.pending_in {
                paint_pending(ui, track, start, self.current_time);
            }
            let hit = self.show_clip_blocks(ui, track, &pointer);
            clicked = self.press_track(ui, track, &pointer, hit);
            if pointer.held || pointer.pressed || (pointer.released && self.pin_grab.is_some()) {
                self.drag_track(track, &pointer);
            }
        }
        if pointer.released || !pointer.held {
            self.pin_grab = None;
            self.trimming = None;
            self.scrubbing = false;
            self.last_scrub_target = None;
        }
        if has_video {
            if !modal
                && !pointer.held
                && ui.rect_contains_pointer(track.rect)
                && let (Some(p), Some(meta)) = (pointer.pos, &self.meta)
            {
                let bottom = track.ruler.top() - 6.0;
                self.filmstrip
                    .show_preview(ui.ctx(), p.x, bottom, track.time(p.x), meta);
            }
            paint_playhead(ui, track, self.current_time);
        }
        clicked
    }

    fn show_clip_blocks(&self, ui: &egui::Ui, track: Track, pointer: &Pointer) -> Hit {
        let mut hit = Hit::default();
        for (idx, clip) in self.clips.iter().enumerate() {
            let selected = self.selected_clip_id == Some(clip.id);
            let block = Rect::from_min_max(
                Pos2::new(track.x(clip.start), track.rect.top() - 1.0),
                Pos2::new(track.x(clip.end), track.rect.bottom() + 1.0),
            );
            let radius = CornerRadius::same(4);
            let fill = with_alpha(clip.color, if selected { 95 } else { 52 });
            let outline = Stroke::new(if selected { 2.5 } else { 1.5 }, clip.color);
            ui.painter().rect_filled(block, radius, fill);
            ui.painter()
                .rect_stroke(block, radius, outline, StrokeKind::Inside);

            // Left & right trim grips
            for (is_start, x) in [(true, block.left()), (false, block.right())] {
                let center = Pos2::new(x, block.center().y);
                let mark = Rect::from_center_size(center, Vec2::new(3.0, 18.0));
                ui.painter()
                    .rect_filled(mark, CornerRadius::same(2), clip.color);
                let grip = Rect::from_center_size(center, Vec2::new(10.0, block.height()));
                if pointer.pos.is_some_and(|p| grip.contains(p)) {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    if pointer.pressed && self.trimming.is_none() {
                        hit.trim = Some((clip.id, is_start));
                    }
                }
            }

            let flag = paint_flag(ui, track, block, idx, clip, selected);
            if pointer.pressed
                && hit.trim.is_none()
                && self.trimming.is_none()
                && pointer
                    .pos
                    .is_some_and(|p| block.contains(p) || flag.contains(p))
            {
                hit.clip = Some(clip.id);
            }
        }
        hit
    }

    /// Decide what a press starts: moving the playhead, trimming or scrubbing.
    fn press_track(
        &mut self,
        ui: &egui::Ui,
        track: Track,
        pointer: &Pointer,
        hit: Hit,
    ) -> Option<u64> {
        // The handle has its own row, clear of the clip labels and trim grips.
        let handle = Rect::from_center_size(
            Pos2::new(track.handle_x(track.x(self.current_time)), track.head_y()),
            Vec2::new(32.0, 24.0),
        );
        let over_handle = pointer.pos.is_some_and(|p| handle.contains(p));
        let zone = ui.interact(
            Rect::from_min_max(track.ruler.min, track.rect.max),
            ui.scope_id().with("timeline_scrub"),
            Sense::click_and_drag(),
        );
        let mut clicked = None;
        if pointer.pressed && zone.contains_pointer() {
            self.pause_for_edit();
            self.last_scrub_target = None;
            if over_handle {
                self.scrubbing = true;
                self.pin_grab = pointer
                    .pos
                    .map(|p| (p.x - track.rect.left(), self.current_time));
            } else if let Some(trim) = hit.trim {
                self.trimming = Some(trim);
                self.selected_clip_id = Some(trim.0);
            } else {
                let on_label = pointer.pos.is_some_and(|p| p.y < track.rect.top());
                clicked = hit.clip.filter(|_| on_label);
                self.scrubbing = clicked.is_none();
                self.selected_clip_id = hit.clip;
            }
        }
        if self.pin_grab.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if over_handle && zone.contains_pointer() && self.trimming.is_none() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        clicked
    }

    fn drag_track(&mut self, track: Track, pointer: &Pointer) {
        let Some(p) = pointer.pos else {
            return;
        };
        let duration = track.duration;
        let scale = if self.zoom > 1.0 { 100.0 } else { 10.0 };
        let time = ((track.time(p.x) * scale).round() / scale).min(duration);
        if let Some((id, is_start)) = self.trimming {
            let Some(clip) = self.clips.iter_mut().find(|c| c.id == id) else {
                return;
            };
            let edge = if is_start {
                clip.start = time.clamp(0.0, (clip.end - MIN_CLIP).max(0.0));
                clip.start
            } else {
                clip.end = time.clamp((clip.start + MIN_CLIP).min(duration), duration);
                clip.end
            };
            self.edit_buffers
                .insert(id, (edit_time(clip.start), edit_time(clip.end)));
            self.scrub_to_time(edge);
            self.sync_gif_settings_to_engine();
        } else if self.scrubbing {
            let target = match self.pin_grab {
                None => time,
                // Move by the pointer delta so grabbing an edge won't jump
                // the playhead, even on a long, zoomed-out video.
                Some((start_x, start_time)) => {
                    let delta = p.x - track.rect.left() - start_x;
                    if delta == 0.0 {
                        start_time
                    } else if p.x <= track.rect.left() {
                        0.0
                    } else if p.x >= track.rect.right() {
                        duration
                    } else {
                        (start_time + delta as f64 * duration / track.rect.width() as f64)
                            .clamp(0.0, duration)
                    }
                }
            };
            if target != self.current_time {
                self.scrub_to_time(target);
            }
            self.selected_clip_id = clip_at(&self.clips, self.current_time, self.selected_clip_id)
                .map(|i| self.clips[i].id);
        }
    }

    /// The strip of clips in output order. Returns a clicked clip.
    fn show_clip_order(&self, ui: &mut egui::Ui) -> Option<u64> {
        let total = total_clip_duration(&self.clips);
        let mut clicked = None;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.strong("Clip order");
                ui.weak("Click a clip to jump");
            });
            ui.add_space(10.0);

            // Leave room for the total on the right.
            let width = (ui.available_width() - 144.0).max(80.0);
            let (bar, _) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::hover());
            ui.painter()
                .rect_filled(bar, CornerRadius::same(4), ui.visuals().extreme_bg_color);
            if self.clips.is_empty() {
                ui.painter().text(
                    bar.center(),
                    Align2::CENTER_CENTER,
                    "Add clips to preview the sequence",
                    FontId::proportional(11.0),
                    ui.visuals().weak_text_color(),
                );
            } else {
                clicked = self.show_order_segments(ui, bar, total);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.monospace(format!("{total:.1}s total"));
            });
        });
        clicked
    }

    fn show_order_segments(&self, ui: &egui::Ui, bar: Rect, total: f64) -> Option<u64> {
        let count = self.clips.len() as f32;
        let gap = (bar.width() / count * 0.1).min(4.0);
        let inner_w = (bar.width() - 4.0 - gap * (count - 1.0)).max(1.0);
        // Every clip gets a minimum width. The rest is shared by duration.
        let min_w = (inner_w / count * 0.5).min(50.0);
        let spare = inner_w - min_w * count;
        let pressed = !self.modal_open() && ui.input(|i| i.pointer.primary_clicked());
        let mut clicked = None;
        let mut x = bar.left() + 2.0;
        for (idx, clip) in self.clips.iter().enumerate() {
            let share = if total > 0.0 {
                (clip.duration() / total) as f32
            } else {
                1.0 / count
            };
            let width = min_w + spare * share;
            let segment = Rect::from_min_size(
                Pos2::new(x, bar.top() + 2.0),
                Vec2::new(width, bar.height() - 4.0),
            );
            self.paint_order_segment(ui, segment, idx, clip);
            // The Undo message can cover this strip.
            if pressed && ui.rect_contains_pointer(segment) {
                clicked = Some(clip.id);
            }
            x += width + gap;
        }
        clicked
    }

    fn paint_order_segment(&self, ui: &egui::Ui, segment: Rect, idx: usize, clip: &Clip) {
        let radius = CornerRadius::same(3);
        // While selecting, fade the clips that are not selected.
        let picked = self.selection.is_empty() || self.selection.contains(&clip.id);
        let (fill, text) = if picked {
            (clip.color, ON_CLIP)
        } else {
            (
                clip.color.gamma_multiply(0.3),
                ui.visuals().weak_text_color(),
            )
        };
        let pen = ui.painter();
        pen.rect_filled(segment, radius, fill);
        if self.selected_clip_id == Some(clip.id) {
            let outline = Stroke::new(2.0, ui.visuals().strong_text_color());
            pen.rect_stroke(segment, radius, outline, StrokeKind::Inside);
        }
        let font = FontId::monospace(10.5);
        if segment.width() > 18.0 {
            let label = if segment.width() > 50.0 {
                format!("Clip {}", idx + 1)
            } else {
                (idx + 1).to_string()
            };
            let at = segment.left_center() + Vec2::new(5.0, 0.0);
            pen.text(at, Align2::LEFT_CENTER, label, font.clone(), text);
        }
        if segment.width() > 88.0 {
            let label = format!("{:.1}s", clip.duration());
            let at = segment.right_center() - Vec2::new(8.0, 0.0);
            pen.text(at, Align2::RIGHT_CENTER, label, font, text);
        }
    }
}

fn paint_ruler(ui: &egui::Ui, track: Track, zoom: f32) {
    const STEPS: [f64; 15] = [
        0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0,
    ];
    let Track {
        ruler,
        rect,
        duration,
    } = track;
    let raw_step = duration / (8.0 * zoom).round().max(6.0) as f64;
    let step = STEPS.into_iter().find(|s| *s >= raw_step).unwrap_or(900.0);
    let color = ui.visuals().weak_text_color();
    let label = |x, align, text| {
        let at = Pos2::new(x, ruler.top() + 2.0);
        ui.painter()
            .text(at, align, text, FontId::monospace(10.0), color);
    };
    // Only lay out labels in view. A long video has thousands.
    let per_px = duration / rect.width() as f64;
    let left = (ui.clip_rect().left() - rect.left()) as f64 * per_px;
    let right = (ui.clip_rect().right() - rect.left()) as f64 * per_px;
    let first = ((left / step).floor() - 1.0).max(0.0) as u64;
    for n in first.. {
        let time = n as f64 * step;
        let x = track.x(time);
        if time >= duration || time > right + step || x > rect.right() - 84.0 {
            break;
        }
        let align = if n == 0 {
            Align2::LEFT_TOP
        } else {
            Align2::CENTER_TOP
        };
        let text = if step < 1.0 {
            fmt_time(time)
        } else {
            fmt_ruler(time + 1e-7)
        };
        label(x, align, text);
    }
    let end = if step < 1.0 {
        fmt_time(duration)
    } else {
        fmt_ruler(duration)
    };
    label(rect.right(), Align2::RIGHT_TOP, end);
}

/// The range between a marked start and the playhead.
fn paint_pending(ui: &egui::Ui, track: Track, start: f64, now: f64) {
    let color = ui.visuals().warn_fg_color;
    let (a, b) = (track.x(start.min(now)), track.x(start.max(now)));
    if b - a > 2.0 {
        let range = Rect::from_x_y_ranges(a..=b, track.rect.y_range());
        let radius = CornerRadius::same(3);
        ui.painter()
            .rect_filled(range, radius, with_alpha(color, 48));
        ui.painter()
            .rect_stroke(range, radius, Stroke::new(1.5, color), StrokeKind::Inside);
    }
    ui.painter().vline(
        track.x(start),
        track.rect.y_range().expand(6.0),
        Stroke::new(2.0, color),
    );
}

/// The label floating above a clip. Returns its area.
fn paint_flag(
    ui: &egui::Ui,
    track: Track,
    block: Rect,
    idx: usize,
    clip: &Clip,
    selected: bool,
) -> Rect {
    let text = if selected || block.width() >= 114.0 {
        format!("Clip {} · {:.1}s", idx + 1, clip.duration())
    } else {
        (idx + 1).to_string()
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text, FontId::monospace(10.0), ON_CLIP);
    let width = galley.size().x + 10.0;
    let left = if block.left() + width > track.rect.right() {
        (block.right() - width).max(track.rect.left())
    } else {
        block.left()
    };
    let flag = Rect::from_min_size(
        Pos2::new(left, track.rect.top() - 36.0),
        Vec2::new(width, 16.0),
    );
    ui.painter()
        .rect_filled(flag, CornerRadius::same(3), clip.color);
    ui.painter()
        .galley(flag.min + Vec2::new(5.0, 2.0), galley, ON_CLIP);
    flag
}

fn paint_playhead(ui: &egui::Ui, track: Track, time: f64) {
    let color = ui.visuals().strong_text_color();
    let pen = ui.painter();
    let x = track.x(time);
    pen.vline(x, track.rect.y_range().expand(8.0), Stroke::new(2.0, color));
    let (center, y) = (track.handle_x(x), track.head_y());
    let top = y - 8.0;
    pen.add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(center - 10.0, top),
            Pos2::new(center + 10.0, top),
            Pos2::new(center + 10.0, y + 2.0),
            Pos2::new(x, y + 9.0),
            Pos2::new(center - 10.0, y + 2.0),
        ],
        color,
        Stroke::NONE,
    ));
    for offset in [-3.0, 0.0, 3.0] {
        pen.vline(
            center + offset,
            top + 2.5..=top + 7.5,
            Stroke::new(1.2, ui.visuals().panel_fill),
        );
    }
}
