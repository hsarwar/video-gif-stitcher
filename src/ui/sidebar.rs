use eframe::egui::{self, Align, Frame, Layout, Panel, ScrollArea, Stroke};

use crate::state::{MIN_CLIP, edit_time, parse_time_input, total_clip_duration};
use crate::ui::{
    StitcherApp,
    icons::{self, Icon},
};

impl StitcherApp {
    pub fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        Panel::right("sidebar")
            .exact_size(360.0)
            .resizable(false)
            .show(ui, |ui| {
                let total = total_clip_duration(&self.clips);
                ui.horizontal(|ui| {
                    ui.strong(format!("Clips  ·  {}", self.clips.len()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(format!("{total:.1}s total"));
                    });
                });
                ui.add_space(6.0);

                // Manual add range form
                Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Both boxes share the row, less the dash, button and gaps.
                        let box_width = (ui.available_width() - 85.0) / 2.0;
                        let s_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.add_start_text)
                                .desired_width(box_width)
                                .hint_text("Start time"),
                        );
                        ui.label("–");
                        let e_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.add_end_text)
                                .desired_width(box_width)
                                .hint_text("End time"),
                        );
                        let submitted_enter = (s_resp.lost_focus() || e_resp.lost_focus())
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let clicked_add = ui
                            .add_enabled(
                                self.meta.is_some(),
                                egui::Button::new("+ Add").min_size(egui::Vec2::new(ui.available_width(), 0.0)),
                            )
                            .clicked();

                        if (clicked_add || submitted_enter) && self.meta.is_some() {
                            let dur = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
                            match (
                                parse_time_input(&self.add_start_text),
                                parse_time_input(&self.add_end_text),
                            ) {
                                (Some(s), Some(e)) => {
                                    if s < 0.0 || e > dur || e <= s {
                                        self.form_msg = format!(
                                            "Range must be 0 – {dur:.1}s (end > start)."
                                        );
                                    } else if self.add_clip(s, e) {
                                        self.form_msg.clear();
                                        self.add_start_text.clear();
                                        self.add_end_text.clear();
                                    }
                                }
                                _ => {
                                    self.form_msg =
                                        "Enter seconds (45) or mm:ss (1:15).".into();
                                }
                            }
                        }
                    });
                });

                if !Self::auto_cut_in_bar(ui.ctx()) {
                    Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| self.auto_cut_controls(ui));
                    });
                }

                if !self.form_msg.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.form_msg);
                }
                ui.add_space(6.0);

                if !self.clips.is_empty() {
                    ui.horizontal(|ui| {
                        let selected = self.selection.len();
                        ui.set_min_height(26.0);
                        if selected > 0 {
                            ui.strong(format!("{selected} selected"));
                        } else {
                            ui.weak("Drag to reorder · Ctrl+click to select");
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if selected > 0 {
                                if ui.small_button("Cancel").on_hover_text("Esc").clicked() {
                                    self.selection.clear();
                                }
                                if icons::button(ui, true, Icon::Trash, "Delete selected clips [Delete]").clicked() {
                                    self.delete_selected();
                                }
                            } else if ui.small_button("Clear all").clicked() {
                                self.pause_for_edit();
                                self.pending_in = None;
                                self.delete_clips(|_| true);
                            }
                        });
                                    });
                }

                // Only the clip cards scroll. Keep their controls visible.
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if self.clips.is_empty() {
                        Frame::group(ui.style()).show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(12.0);
                                ui.weak(
                                    "Press the blue + button to start a clip,\nor use Auto cut for the whole video.\nFor a custom range, mark the start with I and the end with O.",
                                );
                                ui.add_space(12.0);
                            });
                        });
                    } else {
                        let mut action_remove: Option<u64> = None;
                        let mut action_apply: Option<(u64, f64, f64)> = None;
                        let mut reorder: Option<(usize, usize)> = None;
                        let dur = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
                        let pointer_pos = ui.input(|i| i.pointer.latest_pos());
                        let pointer_released = ui.input(|i| i.pointer.any_released());
                        let mut card_rects: Vec<(usize, egui::Rect)> = Vec::new();
                        let clip_count = self.clips.len();
                        let modifiers = crate::ui::edits::click_modifiers(ui);
                        let selecting = modifiers.command || modifiers.shift;

                        for idx in 0..clip_count {
                            let clip = self.clips[idx].clone();
                            let is_active = self.selected_clip_id == Some(clip.id);
                            let entry = self.edit_buffers.entry(clip.id).or_insert_with(|| {
                                (edit_time(clip.start), edit_time(clip.end))
                            });

                            let mut frame = Frame::group(ui.style());
                            if is_active {
                                frame = frame.stroke(Stroke::new(2.0, clip.color));
                            }

                            if self.selection.contains(&clip.id) {
                                let tint = ui.visuals().selection.bg_fill;
                                frame = frame.fill(crate::state::with_alpha(tint, 90));
                            }

                            let mut over_control = false;
                            let resp = frame
                                .show(ui, |ui| {
                                    // The card is a button, so its text is not selectable.
                                    ui.style_mut().interaction.selectable_labels = false;
                                    ui.horizontal(|ui| {
                                        let handle = icons::button(ui,true,Icon::Grip,"Drag to reorder clip");
                                        over_control |= handle.contains_pointer();
                                        if handle.drag_started() {
                                            self.dragging_clip_id = Some(clip.id);
                                        }
                                        if handle.hovered() || self.dragging_clip_id == Some(clip.id)
                                        {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                        }

                                        ui.strong(format!(
                                            "Clip {}  ·  {:.1}s",
                                            idx + 1,
                                            clip.duration(),
                                        ));

                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            let trash =
                                                icons::button(ui, true, Icon::Trash, "Remove clip");
                                            over_control |= trash.contains_pointer();
                                            if trash.clicked() {
                                                action_remove = Some(clip.id);
                                            }
                                        });
                                    });

                                    ui.horizontal(|ui| {
                                        ui.weak("Start");
                                        let s_ed = ui.add(
                                            egui::TextEdit::singleline(&mut entry.0)
                                                .desired_width(84.0)
                                                .font(egui::TextStyle::Monospace),
                                        );
                                        ui.add_space(4.0);
                                        ui.weak("End");
                                        let e_ed = ui.add(
                                            egui::TextEdit::singleline(&mut entry.1)
                                                .desired_width(84.0)
                                                .font(egui::TextStyle::Monospace),
                                        );

                                        over_control |=
                                            s_ed.contains_pointer() || e_ed.contains_pointer();
                                        let commit = (s_ed.lost_focus() || e_ed.lost_focus())
                                            && !s_ed.has_focus()
                                            && !e_ed.has_focus();
                                        if commit {
                                            if let (Some(s), Some(e)) = (
                                                parse_time_input(&entry.0),
                                                parse_time_input(&entry.1),
                                            ) {
                                                let s = if entry.0 == edit_time(clip.start) { clip.start } else { s };
                                                let e = if entry.1 == edit_time(clip.end) { clip.end } else { e };
                                                if s >= 0.0 && e <= dur && e - s >= MIN_CLIP - 1e-6 {
                                                    if s != clip.start || e != clip.end {
                                                        action_apply = Some((clip.id, s, e));
                                                    }
                                                } else {
                                                    entry.0 = edit_time(clip.start);
                                                    entry.1 = edit_time(clip.end);
                                                }
                                            } else {
                                                entry.0 = edit_time(clip.start);
                                                entry.1 = edit_time(clip.end);
                                            }
                                        }
                                    });
                                })
                                .response;

                            // Persistent color bar on left edge so you can always track each clip when reordering.
                            let rect = resp.rect;
                            ui.painter().line_segment(
                                [
                                    egui::Pos2::new(rect.left() + 2.5, rect.top() + 3.0),
                                    egui::Pos2::new(rect.left() + 2.5, rect.bottom() - 3.0),
                                ],
                                Stroke::new(5.0, clip.color),
                            );
                            // A click anywhere on the card jumps to the clip, except on
                            // its controls. With Ctrl or Shift held the whole card
                            // selects and nothing on it reacts.
                            if (selecting || !over_control)
                                && self.dragging_clip_id.is_none()
                                && !self.modal_open()
                                && ui.rect_contains_pointer(rect)
                            {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                if ui.input(|i| i.pointer.primary_clicked()) {
                                    self.click_clip(clip.id, modifiers);
                                }
                                if selecting && ui.input(|i| i.pointer.primary_clicked()) {
                                    // Leave any time box, so the Delete key works.
                                    ui.memory_mut(|m| {
                                        if let Some(id) = m.focused() {
                                            m.surrender_focus(id);
                                        }
                                    });
                                }
                            }
                            card_rects.push((idx, rect));
                            ui.add_space(4.0);
                        }

                        if let Some(drag_id) = self.dragging_clip_id {
                            if let Some(pos) = pointer_pos {
                                if let Some(from_idx) =
                                    self.clips.iter().position(|c| c.id == drag_id)
                                {
                                    if let Some((to_idx, target_rect)) = card_rects
                                        .iter()
                                        .min_by_key(|(_, r)| (pos.y - r.center().y).abs() as i32)
                                    {
                                        if *to_idx != from_idx {
                                            let y = if *to_idx < from_idx {
                                                target_rect.top() - 2.0
                                            } else {
                                                target_rect.bottom() + 2.0
                                            };
                                            let line_col = ui.visuals().selection.stroke.color;
                                            ui.painter().line_segment(
                                                [
                                                    egui::Pos2::new(target_rect.left(), y),
                                                    egui::Pos2::new(target_rect.right(), y),
                                                ],
                                                Stroke::new(2.5, line_col),
                                            );
                                            if pointer_released {
                                                reorder = Some((from_idx, *to_idx));
                                            }
                                        }
                                    }
                                }
                            }
                            if pointer_released {
                                self.dragging_clip_id = None;
                            }
                        }

                        if let Some((from, to)) = reorder {
                            let moved = self.clips.remove(from);
                            self.clips.insert(to, moved);
                            self.sync_gif_settings_to_engine();
                            self.show_toast(format!("Moved clip to position {}", to + 1));
                        }
                        if let Some(id) = action_remove.filter(|_| !selecting) {
                            self.delete_clips(|c| c.id == id);
                        }
                        if let Some((id, s, e)) = action_apply {
                            if let Some(c) = self.clips.iter_mut().find(|c| c.id == id) {
                                c.start = s;
                                c.end = e;
                                self.edit_buffers
                                    .insert(id, (edit_time(s), edit_time(e)));
                                self.pause_for_edit();
                                self.selected_clip_id = Some(id);
                                self.jump_to_time(s);
                                self.sync_gif_settings_to_engine();
                            }
                        }
                    }
                });
            });
    }
}
