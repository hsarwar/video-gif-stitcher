use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Panel, Pos2, Rect,
    RichText, ScrollArea, Sense, Stroke, Vec2,
};

use crate::state::{
    ACCENT, AMBER, BG_ELEVATED, BG_INPUT, BG_PANEL, BORDER, BORDER_SUBTLE, PreviewMode,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, fmt_ruler, total_clip_duration, with_alpha,
};
use crate::ui::StitcherApp;

impl StitcherApp {
    pub fn render_timeline(&mut self, ui: &mut egui::Ui) {
        let duration = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
        let has_video = duration > 0.0;

        Panel::bottom("timeline")
            .exact_size(248.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .outer_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 5,
                        bottom: 10,
                    }),
            )
            .show(ui, |ui| {
                // Toolbar
                let mut jump_clip: Option<u64> = None;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("SOURCE TIMELINE")
                            .size(11.0)
                            .strong()
                            .color(TEXT_SECONDARY),
                    );
                    ui.add_space(6.0);

                    // Legend pills
                    for clip in &self.clips {
                        let resp = ui
                            .horizontal(|ui| {
                                let (dr, _) =
                                    ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                                ui.painter().circle_filled(dr.center(), 3.5, clip.color);
                                ui.label(
                                    RichText::new(format!("{:.0}–{:.0}s", clip.start, clip.end))
                                        .monospace()
                                        .size(11.0)
                                        .color(TEXT_SECONDARY),
                                )
                            })
                            .response
                            .interact(Sense::click());
                        if resp.clicked() {
                            jump_clip = Some(clip.id);
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::new()
                            .fill(BG_INPUT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(2))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("+").color(TEXT_SECONDARY),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .clicked()
                                    {
                                        self.zoom = (self.zoom + 0.5).min(12.0);
                                    }
                                    let zlabel = if (self.zoom - 1.0).abs() < 0.05 {
                                        "Fit".into()
                                    } else {
                                        format!("{:.1}×", self.zoom)
                                    };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(zlabel)
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(TEXT_PRIMARY),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .clicked()
                                    {
                                        self.zoom = 1.0;
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("−").color(TEXT_SECONDARY),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .clicked()
                                    {
                                        self.zoom = (self.zoom - 0.5).max(1.0);
                                    }
                                });
                            });
                    });
                });

                ui.add_space(6.0);

                // Scrollable zoomable source track
                let avail_w = ui.available_width();
                let track_w = (avail_w * self.zoom).max(avail_w);

                ScrollArea::horizontal()
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let total_h = 112.0;
                        let (outer_rect, _) =
                            ui.allocate_exact_size(Vec2::new(track_w, total_h), Sense::hover());

                        let ruler_rect = Rect::from_min_size(
                            outer_rect.min,
                            Vec2::new(track_w, 18.0),
                        );
                        let flags_band_h = 24.0;
                        let track_rect = Rect::from_min_size(
                            Pos2::new(outer_rect.left(), ruler_rect.bottom() + flags_band_h),
                            Vec2::new(track_w, 60.0),
                        );

                        // Ruler ticks
                        if has_video {
                            let target_steps = (8.0 * self.zoom).round().max(6.0) as i32;
                            let raw_step = duration / target_steps as f64;
                            let nice = [2.0, 5.0, 10.0, 15.0, 20.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0];
                            let step = nice.iter().copied().find(|s| *s >= raw_step).unwrap_or(900.0);
                            let mut s = 0.0;
                            while s < duration {
                                let x = track_rect.left() + (s / duration) as f32 * track_rect.width();
                                let align = if s == 0.0 {
                                    Align2::LEFT_TOP
                                } else {
                                    Align2::CENTER_TOP
                                };
                                ui.painter().text(
                                    Pos2::new(x, ruler_rect.top() + 2.0),
                                    align,
                                    fmt_ruler(s),
                                    FontId::monospace(10.0),
                                    TEXT_MUTED,
                                );
                                s += step;
                            }
                            ui.painter().text(
                                Pos2::new(track_rect.right(), ruler_rect.top() + 2.0),
                                Align2::RIGHT_TOP,
                                fmt_ruler(duration),
                                FontId::monospace(10.0),
                                TEXT_MUTED,
                            );
                        }

                        // Filmstrip background & lazy thumbnails
                        ui.painter().rect_filled(
                            track_rect,
                            CornerRadius::same(6),
                            Color32::from_rgb(0x0c, 0x0e, 0x14),
                        );

                        let thumb_count = self.thumbnails.len();
                        if has_video && thumb_count > 0 {
                            let cell_w = track_rect.width() / thumb_count as f32;
                            for (i, tex_opt) in self.thumbnails.iter().enumerate() {
                                let cell = Rect::from_min_size(
                                    Pos2::new(track_rect.left() + i as f32 * cell_w + 0.5, track_rect.top() + 1.0),
                                    Vec2::new((cell_w - 1.0).max(1.0), track_rect.height() - 2.0),
                                );
                                if let Some(tex) = tex_opt.as_ref() {
                                    ui.painter().image(
                                        tex.id(),
                                        cell,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        with_alpha(Color32::WHITE, 210),
                                    );
                                } else {
                                    ui.painter().rect_filled(
                                        cell,
                                        CornerRadius::ZERO,
                                        Color32::from_rgb(0x14, 0x18, 0x24),
                                    );
                                }
                            }
                        }

                        ui.painter().rect_stroke(
                            track_rect,
                            CornerRadius::same(6),
                            Stroke::new(1.0, BORDER),
                            egui::StrokeKind::Inside,
                        );

                        // Pending IN-OUT highlight
                        if has_video {
                            if let Some(in_t) = self.pending_in {
                                let a = in_t.min(self.current_time);
                                let b = in_t.max(self.current_time);
                                let xa = track_rect.left() + (a / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                                let xb = track_rect.left() + (b / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                                if xb - xa > 2.0 {
                                    let pr = Rect::from_min_max(
                                        Pos2::new(xa, track_rect.top()),
                                        Pos2::new(xb, track_rect.bottom()),
                                    );
                                    ui.painter().rect_filled(pr, CornerRadius::same(4), with_alpha(AMBER, 42));
                                    ui.painter().rect_stroke(
                                        pr,
                                        CornerRadius::same(4),
                                        Stroke::new(1.5, AMBER),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                let xi = track_rect.left() + (in_t / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                                ui.painter().line_segment(
                                    [Pos2::new(xi, track_rect.top() - 6.0), Pos2::new(xi, track_rect.bottom() + 6.0)],
                                    Stroke::new(2.0, AMBER),
                                );
                            }
                        }

                        // Interactions: trim handles first, then clip blocks, then track scrub
                        let pointer_pos = ui.input(|i| i.pointer.interact_pos());
                        let pointer_down = ui.input(|i| i.pointer.primary_pressed());
                        let pointer_held = ui.input(|i| i.pointer.primary_down());
                        let pointer_released = ui.input(|i| i.pointer.any_released());

                        let mut started_trim: Option<(u64, bool)> = None;
                        let mut clicked_clip: Option<u64> = None;

                        if has_video {
                            for (idx, clip) in self.clips.iter().enumerate() {
                                let x0 = track_rect.left() + (clip.start / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                                let x1 = track_rect.left() + (clip.end / duration).clamp(0.0, 1.0) as f32 * track_rect.width();
                                let block = Rect::from_min_max(
                                    Pos2::new(x0, track_rect.top() - 1.0),
                                    Pos2::new((x1).max(x0 + 8.0), track_rect.bottom() + 1.0),
                                );
                                let is_sel = self.selected_clip_id == Some(clip.id);

                                ui.painter().rect_filled(block, CornerRadius::same(5), with_alpha(clip.color, 65));
                                ui.painter().rect_stroke(
                                    block,
                                    CornerRadius::same(5),
                                    Stroke::new(2.0, clip.color),
                                    egui::StrokeKind::Inside,
                                );
                                if is_sel {
                                    ui.painter().rect_stroke(
                                        block.expand(2.0),
                                        CornerRadius::same(6),
                                        Stroke::new(1.5, with_alpha(Color32::WHITE, 110)),
                                        egui::StrokeKind::Outside,
                                    );
                                }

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
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                            if pointer_down && self.trimming.is_none() {
                                                started_trim = Some((clip.id, is_left));
                                            }
                                        }
                                    }
                                }

                                // Floating clip flag above block
                                let flag_text = format!(
                                    "Clip {} · {:.1}–{:.1}s",
                                    idx + 1,
                                    clip.start,
                                    clip.end
                                );
                                let galley = ui.painter().layout_no_wrap(
                                    flag_text,
                                    FontId::monospace(10.0),
                                    if clip.color == ACCENT {
                                        Color32::WHITE
                                    } else {
                                        Color32::from_rgb(0x0e, 0x10, 0x15)
                                    },
                                );
                                let fw = galley.size().x + 12.0;
                                let fx = if block.left() + fw > track_rect.right() {
                                    (block.right() - fw).max(track_rect.left())
                                } else {
                                    block.left()
                                };
                                let flag_rect = Rect::from_min_size(
                                    Pos2::new(fx, track_rect.top() - 21.0),
                                    Vec2::new(fw, 17.0),
                                );
                                ui.painter().rect_filled(flag_rect, CornerRadius::same(4), clip.color);
                                ui.painter().galley(flag_rect.min + Vec2::new(6.0, 2.0), galley, Color32::WHITE);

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

                        if let Some(t) = started_trim {
                            self.trimming = Some(t);
                            self.selected_clip_id = Some(t.0);
                        } else if let Some(cid) = clicked_clip {
                            jump_clip = Some(cid);
                        }

                        // Scrub on ruler or empty track
                        let scrub_zone = Rect::from_min_max(ruler_rect.min, track_rect.max);
                        let scrub_resp = ui.interact(
                            scrub_zone,
                            ui.scope_id().with("timeline_scrub"),
                            Sense::click_and_drag(),
                        );
                        if has_video
                            && self.trimming.is_none()
                            && started_trim.is_none()
                            && clicked_clip.is_none()
                            && (scrub_resp.drag_started() || scrub_resp.clicked())
                        {
                            self.scrubbing = true;
                            if self.mode == PreviewMode::Gif {
                                self.set_mode(PreviewMode::Source);
                            }
                        }

                        if has_video && pointer_held {
                            if let Some(p) = pointer_pos {
                                let ratio = ((p.x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0) as f64;
                                let t = (ratio * duration * 10.0).round() / 10.0;
                                if let Some((cid, is_start)) = self.trimming {
                                    let mut seek_target: Option<f64> = None;
                                    if let Some(c) = self.clips.iter_mut().find(|c| c.id == cid) {
                                        if is_start {
                                            c.start = t.clamp(0.0, (c.end - 0.3).max(0.0));
                                            seek_target = Some(c.start);
                                        } else {
                                            c.end = t.clamp((c.start + 0.3).min(duration), duration);
                                            seek_target = Some(c.end);
                                        }
                                        self.edit_buffers.insert(
                                            cid,
                                            (format!("{:.1}s", c.start), format!("{:.1}s", c.end)),
                                        );
                                    }
                                    if let Some(st) = seek_target {
                                        self.jump_to_time(st);
                                        self.sync_gif_settings_to_engine();
                                    }
                                } else if self.scrubbing {
                                    self.jump_to_time(t);
                                }
                            }
                        }

                        if pointer_released {
                            self.trimming = None;
                            self.scrubbing = false;
                        }

                        // White Playhead
                        if has_video {
                            let px = track_rect.left()
                                + (self.current_time / duration).clamp(0.0, 1.0) as f32
                                    * track_rect.width();
                            ui.painter().line_segment(
                                [
                                    Pos2::new(px, track_rect.top() - 8.0),
                                    Pos2::new(px, track_rect.bottom() + 8.0),
                                ],
                                Stroke::new(2.0, Color32::WHITE),
                            );
                            let tri = vec![
                                Pos2::new(px - 5.0, track_rect.top() - 10.0),
                                Pos2::new(px + 5.0, track_rect.top() - 10.0),
                                Pos2::new(px, track_rect.top() - 3.0),
                            ];
                            ui.painter()
                                .add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
                        }
                    });

                ui.add_space(6.0);

                // Dashed divider above stitched bar
                let sdiv = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [sdiv.left_top(), sdiv.right_top()],
                    Stroke::new(1.0, BORDER),
                );
                ui.add_space(8.0);

                // Stitched Output Order bar
                let total_gif = total_clip_duration(&self.clips);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Output GIF Order")
                                .size(11.0)
                                .strong()
                                .color(TEXT_SECONDARY),
                        );
                        ui.label(
                            RichText::new("Click a clip to jump")
                                .monospace()
                                .size(10.0)
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.add_space(10.0);

                    let pill_w = 132.0;
                    let bar_w = (ui.available_width() - pill_w - 12.0).max(80.0);
                    let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, 30.0), Sense::hover());
                    ui.painter()
                        .rect_filled(bar_rect, CornerRadius::same(5), BG_INPUT);

                    if self.clips.is_empty() {
                        ui.painter().text(
                            bar_rect.center(),
                            Align2::CENTER_CENTER,
                            "Add clips to preview your stitched GIF sequence",
                            FontId::proportional(11.0),
                            TEXT_MUTED,
                        );
                    } else {
                        let gap = 4.0;
                        let inner_w = (bar_rect.width() - 4.0 - gap * (self.clips.len().saturating_sub(1) as f32)).max(1.0);
                        let mut x = bar_rect.left() + 2.0;
                        let pointer_pos = ui.input(|i| i.pointer.interact_pos());
                        let clicked = ui.input(|i| i.pointer.primary_clicked());

                        for (idx, clip) in self.clips.iter().enumerate() {
                            let frac = if total_gif > 0.0 {
                                (clip.duration() / total_gif) as f32
                            } else {
                                1.0 / self.clips.len() as f32
                            };
                            let w = (inner_w * frac).max(54.0).min(bar_rect.right() - 2.0 - x);
                            if w <= 8.0 {
                                break;
                            }
                            let seg = Rect::from_min_size(
                                Pos2::new(x, bar_rect.top() + 2.0),
                                Vec2::new(w, bar_rect.height() - 4.0),
                            );
                            ui.painter().rect_filled(seg, CornerRadius::same(4), clip.color);
                            if self.selected_clip_id == Some(clip.id) {
                                ui.painter().rect_stroke(
                                    seg,
                                    CornerRadius::same(4),
                                    Stroke::new(2.0, Color32::WHITE),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let fg = if clip.color == ACCENT {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(0x0e, 0x10, 0x15)
                            };
                            ui.painter().text(
                                Pos2::new(seg.left() + 8.0, seg.center().y),
                                Align2::LEFT_CENTER,
                                format!("Clip {}", idx + 1),
                                FontId::monospace(10.5),
                                fg,
                            );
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
                                    if seg.contains(p) {
                                        jump_clip = Some(clip.id);
                                    }
                                }
                            }
                            x += w + gap;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::new()
                            .fill(BG_INPUT)
                            .stroke(Stroke::new(1.0, BORDER))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("Final GIF · {total_gif:.1}s"))
                                        .monospace()
                                        .size(11.5)
                                        .color(TEXT_PRIMARY),
                                );
                            });
                    });
                });

                if let Some(cid) = jump_clip {
                    self.jump_to_clip(cid);
                }

                // Keep quiet clip reference used in hover highlight
                let _ = BG_ELEVATED;
            });
    }
}
