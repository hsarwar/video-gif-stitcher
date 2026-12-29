use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Panel, Pos2, Rect, ScrollArea,
    Sense, Stroke, Vec2,
};

use crate::state::{MIN_CLIP, edit_time, fmt_ruler, fmt_time, total_clip_duration, with_alpha};
use crate::ui::StitcherApp;

/// Zoom in until about five seconds fill the window, at least 16×.
fn max_zoom(duration: f64) -> f32 {
    (duration / 5.0).clamp(16.0, 1000.0) as f32
}

impl StitcherApp {
    pub fn render_timeline(&mut self, ui: &mut egui::Ui) {
        let duration = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let has_video = duration > 0.0;
        let visuals = ui.visuals().clone();

        Panel::bottom("timeline")
            .exact_size(246.0)
            .resizable(false)
            .show(ui, |ui| {
                let mut jump_clip: Option<u64> = None;

                let old_zoom = self.zoom;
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
                        if ui
                            .add_enabled(has_video && self.zoom < max_zoom(duration), egui::Button::new("+"))
                            .on_hover_text(
                                "Expand the time scale around the playhead for finer trimming",
                            )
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
                        ui.label("Timeline zoom")
                            .on_hover_text(
                                "Scroll over the timeline to zoom at the pointer. Shift + scroll moves sideways.",
                            );
                    });
                });

                ui.add_space(4.0);

                // Scrollable zoomable source track
                let avail_w = ui.available_width();
                let view = Rect::from_min_size(ui.cursor().min, Vec2::new(avail_w, 126.0));
                let mut wheel_offset = None;
                if has_video
                    && !self.modal_open()
                    && ui.rect_contains_pointer(view)
                    && let Some(p) = ui.input(|i| i.pointer.hover_pos())
                {
                    let factor =
                        ui.input(|i| i.zoom_delta() * (i.smooth_scroll_delta().y / 160.0).exp());
                    let zoom = (self.zoom * factor).clamp(1.0, max_zoom(duration));
                    if zoom != self.zoom {
                        // Keep the moment under the pointer in place.
                        let x = p.x - view.left();
                        let at = (self.timeline_offset + x) / self.zoom;
                        wheel_offset = Some((at * zoom - x).clamp(0.0, avail_w * (zoom - 1.0)));
                        self.zoom = zoom;
                    }
                }
                let track_w = (avail_w * self.zoom).max(avail_w);

                let mut scroll = ScrollArea::horizontal();
                if let Some(offset) = wheel_offset {
                    scroll = scroll.horizontal_scroll_offset(offset);
                } else if has_video && (old_zoom != self.zoom || self.follow_playhead) {
                    let x = (self.current_time / duration) as f32 * track_w;
                    let local = x - self.timeline_offset;
                    // A small adjustment must visibly move the pin, not slide
                    // the whole timeline underneath a centered playhead.
                    if old_zoom != self.zoom || local < 16.0 || local > avail_w - 16.0 {
                        scroll = scroll.horizontal_scroll_offset(
                            (x - avail_w / 2.0).clamp(0.0, track_w - avail_w),
                        );
                    }
                    self.follow_playhead = false;
                }
                let track = scroll.auto_shrink([false, true]).show(ui, |ui| {
                    let total_h = 126.0;
                    let (outer_rect, _) =
                        ui.allocate_exact_size(Vec2::new(track_w, total_h), Sense::hover());

                    let ruler_rect = Rect::from_min_size(outer_rect.min, Vec2::new(track_w, 18.0));
                    let flags_band_h = 38.0;
                    let track_rect = Rect::from_min_size(
                        Pos2::new(outer_rect.left(), ruler_rect.bottom() + flags_band_h),
                        Vec2::new(track_w, 60.0),
                    );

                    // Ruler ticks
                    if has_video {
                        let target_steps = (8.0 * self.zoom).round().max(6.0);
                        let raw_step = duration / target_steps as f64;
                        let nice = [
                            0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 30.0, 60.0, 120.0,
                            300.0, 600.0, 900.0,
                        ];
                        let step = nice
                            .iter()
                            .copied()
                            .find(|s| *s >= raw_step)
                            .unwrap_or(900.0);
                        // Only lay out labels in view. A long video has thousands.
                        let per_px = duration / track_w as f64;
                        let left = (ui.clip_rect().left() - track_rect.left()) as f64 * per_px;
                        let right = (ui.clip_rect().right() - track_rect.left()) as f64 * per_px;
                        let first = ((left / step).floor() - 1.0).max(0.0) as u64;
                        for n in first.. {
                            let s = n as f64 * step;
                            if s >= duration || s > right + step {
                                break;
                            }
                            let x = track_rect.left() + (s / duration) as f32 * track_rect.width();
                            if x > track_rect.right() - 84.0 {
                                break;
                            }
                            let align = if s == 0.0 {
                                Align2::LEFT_TOP
                            } else {
                                Align2::CENTER_TOP
                            };
                            ui.painter().text(
                                Pos2::new(x, ruler_rect.top() + 2.0),
                                align,
                                if step < 1.0 {
                                    fmt_time(s)
                                } else {
                                    fmt_ruler(s + 1e-7)
                                },
                                FontId::monospace(10.0),
                                visuals.weak_text_color(),
                            );
                        }
                        ui.painter().text(
                            Pos2::new(track_rect.right(), ruler_rect.top() + 2.0),
                            Align2::RIGHT_TOP,
                            if step < 1.0 {
                                fmt_time(duration)
                            } else {
                                fmt_ruler(duration)
                            },
                            FontId::monospace(10.0),
                            visuals.weak_text_color(),
                        );
                    }

                    // Filmstrip
                    ui.painter().rect_filled(
                        track_rect,
                        CornerRadius::same(4),
                        visuals.extreme_bg_color,
                    );

                    if has_video {
                        let source = self.fit_source_frame(track_rect);
                        let aspect = source.width() / source.height();
                        self.filmstrip.paint(ui, track_rect, duration, aspect);
                    }

                    ui.painter().rect_stroke(
                        track_rect,
                        CornerRadius::same(4),
                        visuals.widgets.noninteractive.bg_stroke,
                        egui::StrokeKind::Inside,
                    );

                    // Pending IN-OUT highlight
                    let warn_col = visuals.warn_fg_color;
                    if has_video {
                        if let Some(in_t) = self.pending_in {
                            let a = in_t.min(self.current_time);
                            let b = in_t.max(self.current_time);
                            let xa = track_rect.left()
                                + (a / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                            let xb = track_rect.left()
                                + (b / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                            if xb - xa > 2.0 {
                                let pr = Rect::from_min_max(
                                    Pos2::new(xa, track_rect.top()),
                                    Pos2::new(xb, track_rect.bottom()),
                                );
                                ui.painter().rect_filled(
                                    pr,
                                    CornerRadius::same(3),
                                    with_alpha(warn_col, 48),
                                );
                                ui.painter().rect_stroke(
                                    pr,
                                    CornerRadius::same(3),
                                    Stroke::new(1.5, warn_col),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let xi = track_rect.left()
                                + (in_t / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                            ui.painter().line_segment(
                                [
                                    Pos2::new(xi, track_rect.top() - 6.0),
                                    Pos2::new(xi, track_rect.bottom() + 6.0),
                                ],
                                Stroke::new(2.0, warn_col),
                            );
                        }
                    }

                    let pointer_pos = ui.input(|i| i.pointer.interact_pos());
                    let pointer_down = !self.modal_open()
                        && ui.input(|i| i.pointer.primary_pressed());
                    let pointer_held = ui.input(|i| i.pointer.primary_down());
                    let pointer_released = ui.input(|i| i.pointer.any_released());

                    // Give the handle its own row, clear of the clip labels and trim grips.
                    let pin_x = |time: f64| {
                        track_rect.left()
                            + (time / duration).clamp(0.0, 1.0) as f32 * track_rect.width()
                    };
                    let head_y = track_rect.top() - 9.0;
                    let handle_x =
                        |x: f32| x.clamp(track_rect.left() + 10.0, track_rect.right() - 10.0);
                    let over_head = has_video
                        && pointer_pos.is_some_and(|p| {
                            Rect::from_center_size(
                                Pos2::new(handle_x(pin_x(self.current_time)), head_y),
                                Vec2::new(32.0, 24.0),
                            )
                            .contains(p)
                        });
                    let mut started_trim: Option<(u64, bool)> = None;
                    let mut clicked_clip: Option<u64> = None;

                    if has_video {
                        for (idx, clip) in self.clips.iter().enumerate() {
                            let x0 = track_rect.left()
                                + (clip.start / duration).clamp(0.0, 1.0) as f32
                                    * track_rect.width();
                            let x1 = track_rect.left()
                                + (clip.end / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                            let block = Rect::from_min_max(
                                Pos2::new(x0, track_rect.top() - 1.0),
                                Pos2::new(x1, track_rect.bottom() + 1.0),
                            );
                            let is_sel = self.selected_clip_id == Some(clip.id);

                            ui.painter().rect_filled(
                                block,
                                CornerRadius::same(4),
                                with_alpha(clip.color, if is_sel { 95 } else { 52 }),
                            );
                            ui.painter().rect_stroke(
                                block,
                                CornerRadius::same(4),
                                Stroke::new(if is_sel { 2.5 } else { 1.5 }, clip.color),
                                egui::StrokeKind::Inside,
                            );

                            // Left & right trim grips
                            for (is_left, gx) in [(true, block.left()), (false, block.right())] {
                                let grip = Rect::from_center_size(
                                    Pos2::new(gx, block.center().y),
                                    Vec2::new(10.0, block.height()),
                                );
                                ui.painter().rect_filled(
                                    Rect::from_center_size(
                                        Pos2::new(gx, block.center().y),
                                        Vec2::new(3.0, 18.0),
                                    ),
                                    CornerRadius::same(2),
                                    clip.color,
                                );
                                if let Some(p) = pointer_pos {
                                    if grip.contains(p) {
                                        ui.ctx()
                                            .set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                        if pointer_down && self.trimming.is_none() {
                                            started_trim = Some((clip.id, is_left));
                                        }
                                    }
                                }
                            }

                            // Floating clip flag above block
                            let flag_text = if is_sel || block.width() >= 114.0 {
                                format!("Clip {} · {:.1}s", idx + 1, clip.duration())
                            } else {
                                format!("{}", idx + 1)
                            };
                            let galley = ui.painter().layout_no_wrap(
                                flag_text,
                                FontId::monospace(10.0),
                                Color32::from_rgb(0x0e, 0x10, 0x15),
                            );
                            let fw = galley.size().x + 10.0;
                            let fx = if block.left() + fw > track_rect.right() {
                                (block.right() - fw).max(track_rect.left())
                            } else {
                                block.left()
                            };
                            let flag_rect = Rect::from_min_size(
                                Pos2::new(fx, track_rect.top() - 36.0),
                                Vec2::new(fw, 16.0),
                            );
                            ui.painter()
                                .rect_filled(flag_rect, CornerRadius::same(3), clip.color);
                            ui.painter().galley(
                                flag_rect.min + Vec2::new(5.0, 2.0),
                                galley,
                                Color32::from_rgb(0x0e, 0x10, 0x15),
                            );

                            if let Some(p) = pointer_pos {
                                if pointer_down
                                    && started_trim.is_none()
                                    && self.trimming.is_none()
                                    && (block.contains(p) || flag_rect.contains(p))
                                {
                                    clicked_clip = Some(clip.id);
                                }
                            }
                        }
                    }

                    let scrub_zone = Rect::from_min_max(ruler_rect.min, track_rect.max);
                    let scrub_resp = ui.interact(
                        scrub_zone,
                        ui.scope_id().with("timeline_scrub"),
                        Sense::click_and_drag(),
                    );
                    if has_video && pointer_down && scrub_resp.contains_pointer() {
                        self.pause_for_edit();
                        self.last_scrub_target = None;
                        if over_head {
                            self.scrubbing = true;
                            self.pin_grab =
                                pointer_pos.map(|p| (p.x - track_rect.left(), self.current_time));
                        } else if let Some(t) = started_trim {
                            self.trimming = Some(t);
                            self.selected_clip_id = Some(t.0);
                        } else {
                            self.scrubbing = true;
                            self.selected_clip_id = clicked_clip;
                            if let Some(id) = clicked_clip
                                && pointer_pos.is_some_and(|p| p.y < track_rect.top())
                            {
                                self.scrubbing = false;
                                jump_clip = Some(id);
                            }
                        }
                    }

                    if self.pin_grab.is_some()
                        || (over_head && scrub_resp.contains_pointer() && self.trimming.is_none())
                    {
                        ui.ctx().set_cursor_icon(if self.pin_grab.is_some() {
                            egui::CursorIcon::Grabbing
                        } else {
                            egui::CursorIcon::Grab
                        });
                    }
                    if has_video
                        && (pointer_held
                            || pointer_down
                            || (pointer_released && self.pin_grab.is_some()))
                    {
                        if let Some(p) = pointer_pos {
                            let ratio = ((p.x - track_rect.left()) / track_rect.width())
                                .clamp(0.0, 1.0) as f64;
                            let scale = if self.zoom > 1.0 { 100.0 } else { 10.0 };
                            let t = ((ratio * duration * scale).round() / scale).min(duration);
                            if let Some((cid, is_start)) = self.trimming {
                                let mut seek_target: Option<f64> = None;
                                if let Some(c) = self.clips.iter_mut().find(|c| c.id == cid) {
                                    if is_start {
                                        c.start = t.clamp(0.0, (c.end - MIN_CLIP).max(0.0));
                                        seek_target = Some(c.start);
                                    } else {
                                        c.end =
                                            t.clamp((c.start + MIN_CLIP).min(duration), duration);
                                        seek_target = Some(c.end);
                                    }
                                    self.edit_buffers
                                        .insert(cid, (edit_time(c.start), edit_time(c.end)));
                                }
                                if let Some(st) = seek_target {
                                    self.scrub_to_time(st);
                                    self.sync_gif_settings_to_engine();
                                }
                            } else if self.scrubbing {
                                // Move by the pointer delta so grabbing an edge won't jump
                                // the playhead, even on a long, zoomed-out video.
                                let target = if let Some((start_x, start_time)) = self.pin_grab {
                                    let delta = p.x - track_rect.left() - start_x;
                                    if delta == 0.0 {
                                        start_time
                                    } else if p.x <= track_rect.left() {
                                        0.0
                                    } else if p.x >= track_rect.right() {
                                        duration
                                    } else {
                                        (start_time
                                            + delta as f64 * duration / track_rect.width() as f64)
                                            .clamp(0.0, duration)
                                    }
                                } else {
                                    t
                                };
                                if target != self.current_time {
                                    self.scrub_to_time(target);
                                }
                                self.selected_clip_id = crate::state::clip_at(
                                    &self.clips,
                                    self.current_time,
                                    self.selected_clip_id,
                                )
                                .map(|i| self.clips[i].id);
                            }
                        }
                    }

                    if pointer_released || !pointer_held {
                        self.pin_grab = None;
                        self.trimming = None;
                        self.scrubbing = false;
                        self.last_scrub_target = None;
                    }

                    if !self.modal_open()
                        && !pointer_held
                        && ui.rect_contains_pointer(track_rect)
                        && let Some(p) = pointer_pos
                        && let Some(meta) = &self.meta
                    {
                        let ratio = (p.x - track_rect.left()) / track_rect.width();
                        self.filmstrip.show_preview(
                            ui.ctx(),
                            p.x,
                            ruler_rect.top() - 6.0,
                            ratio.clamp(0.0, 1.0) as f64 * duration,
                            meta,
                        );
                    }

                    // Playhead
                    if has_video {
                        let playhead_col = visuals.strong_text_color();
                        let px = pin_x(self.current_time);
                        ui.painter().line_segment(
                            [
                                Pos2::new(px, track_rect.top() - 8.0),
                                Pos2::new(px, track_rect.bottom() + 8.0),
                            ],
                            Stroke::new(2.0, playhead_col),
                        );
                        let cx = handle_x(px);
                        let top = head_y - 8.0;
                        let head = vec![
                            Pos2::new(cx - 10.0, top),
                            Pos2::new(cx + 10.0, top),
                            Pos2::new(cx + 10.0, head_y + 2.0),
                            Pos2::new(px, head_y + 9.0),
                            Pos2::new(cx - 10.0, head_y + 2.0),
                        ];
                        ui.painter().add(egui::Shape::convex_polygon(
                            head,
                            playhead_col,
                            Stroke::NONE,
                        ));
                        for offset in [-3.0, 0.0, 3.0] {
                            ui.painter().line_segment(
                                [
                                    Pos2::new(cx + offset, top + 2.5),
                                    Pos2::new(cx + offset, top + 7.5),
                                ],
                                Stroke::new(1.2, visuals.panel_fill),
                            );
                        }
                    }
                });
                self.timeline_offset = track.state.clamped_offset().x;

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                // Stitched Output Order bar
                let total_gif = total_clip_duration(&self.clips);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.strong("Clip order");
                        ui.weak("Click a clip to jump");
                    });
                    ui.add_space(10.0);

                    let pill_w = 132.0;
                    let bar_w = (ui.available_width() - pill_w - 12.0).max(80.0);
                    let (bar_rect, _) =
                        ui.allocate_exact_size(Vec2::new(bar_w, 28.0), Sense::hover());
                    ui.painter().rect_filled(
                        bar_rect,
                        CornerRadius::same(4),
                        visuals.extreme_bg_color,
                    );

                    if self.clips.is_empty() {
                        ui.painter().text(
                            bar_rect.center(),
                            Align2::CENTER_CENTER,
                            "Add clips to preview the sequence",
                            FontId::proportional(11.0),
                            visuals.weak_text_color(),
                        );
                    } else {
                        let gap = (bar_rect.width() / self.clips.len() as f32 * 0.1).min(4.0);
                        let inner_w = (bar_rect.width()
                            - 4.0
                            - gap * (self.clips.len().saturating_sub(1) as f32))
                            .max(1.0);
                        let min_w = (inner_w / self.clips.len() as f32 * 0.5).min(50.0);
                        let spare = inner_w - min_w * self.clips.len() as f32;
                        let mut x = bar_rect.left() + 2.0;
                        let pointer_pos = ui.input(|i| i.pointer.interact_pos());
                        let clicked = !self.modal_open()
                            && ui.input(|i| i.pointer.primary_clicked());

                        for (idx, clip) in self.clips.iter().enumerate() {
                            let frac = if total_gif > 0.0 {
                                (clip.duration() / total_gif) as f32
                            } else {
                                1.0 / self.clips.len() as f32
                            };
                            let w = min_w + spare * frac;
                            let seg = Rect::from_min_size(
                                Pos2::new(x, bar_rect.top() + 2.0),
                                Vec2::new(w, bar_rect.height() - 4.0),
                            );
                            // While selecting, fade the clips that are not selected.
                            let picked =
                                self.selection.is_empty() || self.selection.contains(&clip.id);
                            let fill = if picked {
                                clip.color
                            } else {
                                clip.color.gamma_multiply(0.3)
                            };
                            ui.painter()
                                .rect_filled(seg, CornerRadius::same(3), fill);
                            if self.selected_clip_id == Some(clip.id) {
                                ui.painter().rect_stroke(
                                    seg,
                                    CornerRadius::same(3),
                                    Stroke::new(2.0, visuals.strong_text_color()),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let fg = if picked {
                                Color32::from_rgb(0x0e, 0x10, 0x15)
                            } else {
                                visuals.weak_text_color()
                            };
                            if w > 18.0 {
                                let label = if w > 50.0 {
                                    format!("Clip {}", idx + 1)
                                } else {
                                    (idx + 1).to_string()
                                };
                                ui.painter().text(
                                    Pos2::new(seg.left() + 5.0, seg.center().y),
                                    Align2::LEFT_CENTER,
                                    label,
                                    FontId::monospace(10.5),
                                    fg,
                                );
                            }
                            if w > 88.0 {
                                ui.painter().text(
                                    Pos2::new(seg.right() - 8.0, seg.center().y),
                                    Align2::RIGHT_CENTER,
                                    format!("{:.1}s", clip.duration()),
                                    FontId::monospace(10.5),
                                    fg,
                                );
                            }
                            if clicked {
                                if let Some(p) = pointer_pos {
                                    // The Undo message can cover this strip.
                                    if seg.contains(p) && ui.rect_contains_pointer(seg) {
                                        jump_clip = Some(clip.id);
                                    }
                                }
                            }
                            x += w + gap;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.monospace(format!("{total_gif:.1}s total"));
                    });
                });

                if let Some(cid) = jump_clip {
                    let modifiers = super::edits::click_modifiers(ui);
                    self.click_clip(cid, modifiers);
                }
            });
    }
}
