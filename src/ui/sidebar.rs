use eframe::egui::{
    self, Align, CursorIcon, Frame, Layout, Panel, Pos2, Rect, ScrollArea, Stroke, TextEdit, Vec2,
};

use super::StitcherApp;
use super::edits::click_modifiers;
use super::icons::{self, Icon};
use crate::state::{Clip, MIN_CLIP, edit_time, parse_time_input, total_clip_duration, with_alpha};

/// A change asked for by a clip card, applied after every card is drawn.
enum Action {
    Remove(u64),
    SetRange(u64, f64, f64),
}

impl StitcherApp {
    pub fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        Panel::right("sidebar")
            .exact_size(360.0)
            .resizable(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("Clips  ·  {}", self.clips.len()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let total = total_clip_duration(&self.clips);
                        ui.weak(format!("{total:.1}s total"));
                    });
                });
                ui.add_space(6.0);
                Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| self.add_range_form(ui));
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
                    ui.horizontal(|ui| self.list_actions(ui));
                }
                // Only the clip cards scroll. Keep their controls visible.
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.clips.is_empty() {
                            empty_hint(ui);
                        } else {
                            self.clip_list(ui);
                        }
                    });
            });
    }

    fn add_range_form(&mut self, ui: &mut egui::Ui) {
        // Both boxes share the row, less the dash, button and gaps.
        let width = (ui.available_width() - 85.0) / 2.0;
        let start = ui.add(
            TextEdit::singleline(&mut self.add_start_text)
                .desired_width(width)
                .hint_text("Start time"),
        );
        ui.label("–");
        let end = ui.add(
            TextEdit::singleline(&mut self.add_end_text)
                .desired_width(width)
                .hint_text("End time"),
        );
        let entered = (start.lost_focus() || end.lost_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let button = egui::Button::new("+ Add").min_size(Vec2::new(ui.available_width(), 0.0));
        let clicked = ui.add_enabled(self.meta.is_some(), button).clicked();
        if clicked || entered {
            self.submit_range_form();
        }
    }

    fn submit_range_form(&mut self) {
        let Some(duration) = self.meta.as_ref().map(|m| m.duration) else {
            return;
        };
        let (Some(start), Some(end)) = (
            parse_time_input(&self.add_start_text),
            parse_time_input(&self.add_end_text),
        ) else {
            self.form_msg = "Enter seconds (45) or mm:ss (1:15).".into();
            return;
        };
        if start < 0.0 || end > duration || end <= start {
            self.form_msg = format!("Range must be 0 – {duration:.1}s (end > start).");
        } else if self.add_clip(start, end) {
            self.form_msg.clear();
            self.add_start_text.clear();
            self.add_end_text.clear();
        }
    }

    /// The line above the cards: what is selected, and what can be cleared.
    fn list_actions(&mut self, ui: &mut egui::Ui) {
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
                let tip = "Delete selected clips [Delete]";
                if icons::button(ui, true, Icon::Trash, tip).clicked() {
                    self.delete_selected();
                }
            } else if ui.small_button("Clear all").clicked() {
                self.pause_for_edit();
                self.pending_in = None;
                self.delete_clips(|_| true);
            }
        });
    }

    fn clip_list(&mut self, ui: &mut egui::Ui) {
        let modifiers = click_modifiers(ui);
        let selecting = modifiers.command || modifiers.shift;
        let mut action = None;
        let mut cards = Vec::with_capacity(self.clips.len());
        for idx in 0..self.clips.len() {
            let clip = self.clips[idx].clone();
            let (rect, over_control) = self.clip_card(ui, idx, &clip, &mut action);
            // A click anywhere on the card jumps to the clip, except on its
            // controls. With Ctrl or Shift held the whole card selects and
            // nothing on it reacts.
            if (selecting || !over_control)
                && self.dragging_clip_id.is_none()
                && !self.modal_open()
                && ui.rect_contains_pointer(rect)
            {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                if ui.input(|i| i.pointer.primary_clicked()) {
                    self.click_clip(clip.id, modifiers);
                    if selecting {
                        // Leave any time box, so the Delete key works.
                        ui.memory_mut(|m| {
                            if let Some(id) = m.focused() {
                                m.surrender_focus(id);
                            }
                        });
                    }
                }
            }
            cards.push(rect);
            ui.add_space(4.0);
        }
        self.drag_to_reorder(ui, &cards);

        match action {
            Some(Action::Remove(id)) if !selecting => self.delete_clips(|c| c.id == id),
            Some(Action::SetRange(id, start, end)) => self.set_clip_range(id, start, end),
            _ => {}
        }
    }

    /// Returns the card's area and whether the pointer is on one of its controls.
    fn clip_card(
        &mut self,
        ui: &mut egui::Ui,
        idx: usize,
        clip: &Clip,
        action: &mut Option<Action>,
    ) -> (Rect, bool) {
        let mut frame = Frame::group(ui.style());
        if self.selected_clip_id == Some(clip.id) {
            frame = frame.stroke(Stroke::new(2.0, clip.color));
        }
        if self.selection.contains(&clip.id) {
            frame = frame.fill(with_alpha(ui.visuals().selection.bg_fill, 90));
        }
        let mut over_control = false;
        let card = frame.show(ui, |ui| {
            // The card is a button, so its text is not selectable.
            ui.style_mut().interaction.selectable_labels = false;
            ui.horizontal(|ui| {
                let handle = icons::button(ui, true, Icon::Grip, "Drag to reorder clip");
                over_control |= handle.contains_pointer();
                if handle.drag_started() {
                    self.dragging_clip_id = Some(clip.id);
                }
                if handle.hovered() || self.dragging_clip_id == Some(clip.id) {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                }
                ui.strong(format!("Clip {}  ·  {:.1}s", idx + 1, clip.duration()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let trash = icons::button(ui, true, Icon::Trash, "Remove clip");
                    over_control |= trash.contains_pointer();
                    if trash.clicked() {
                        *action = Some(Action::Remove(clip.id));
                    }
                });
            });
            ui.horizontal(|ui| over_control |= self.clip_times(ui, clip, action));
        });

        // Persistent color bar on left edge so you can always track each clip when reordering.
        let rect = card.response.rect;
        ui.painter().vline(
            rect.left() + 2.5,
            rect.top() + 3.0..=rect.bottom() - 3.0,
            Stroke::new(5.0, clip.color),
        );
        (rect, over_control)
    }

    /// The Start and End boxes. Returns whether the pointer is on either.
    fn clip_times(&mut self, ui: &mut egui::Ui, clip: &Clip, action: &mut Option<Action>) -> bool {
        let shown = (edit_time(clip.start), edit_time(clip.end));
        let duration = self.meta.as_ref().map_or(0.0, |m| m.duration);
        let typed = self
            .edit_buffers
            .entry(clip.id)
            .or_insert_with(|| shown.clone());
        let time_box = |ui: &mut egui::Ui, text: &mut String| {
            ui.add(
                TextEdit::singleline(text)
                    .desired_width(84.0)
                    .font(egui::TextStyle::Monospace),
            )
        };
        ui.weak("Start");
        let start_box = time_box(ui, &mut typed.0);
        ui.add_space(4.0);
        ui.weak("End");
        let end_box = time_box(ui, &mut typed.1);

        let left = start_box.lost_focus() || end_box.lost_focus();
        if left && !start_box.has_focus() && !end_box.has_focus() {
            // The box rounds what it shows, so untouched text keeps the exact time.
            let read = |text: &String, shown: &String, exact| {
                if text == shown {
                    Some(exact)
                } else {
                    parse_time_input(text)
                }
            };
            let range = read(&typed.0, &shown.0, clip.start)
                .zip(read(&typed.1, &shown.1, clip.end))
                .filter(|(s, e)| *s >= 0.0 && *e <= duration && e - s >= MIN_CLIP - 1e-6);
            match range {
                Some((s, e)) if (s, e) != (clip.start, clip.end) => {
                    *action = Some(Action::SetRange(clip.id, s, e));
                }
                Some(_) => {}
                None => *typed = shown,
            }
        }
        start_box.contains_pointer() || end_box.contains_pointer()
    }

    fn set_clip_range(&mut self, id: u64, start: f64, end: f64) {
        let Some(clip) = self.clips.iter_mut().find(|c| c.id == id) else {
            return;
        };
        (clip.start, clip.end) = (start, end);
        self.edit_buffers
            .insert(id, (edit_time(start), edit_time(end)));
        self.pause_for_edit();
        self.selected_clip_id = Some(id);
        self.jump_to_time(start);
        self.sync_gif_settings_to_engine();
    }

    /// Show where a dragged card would land, and move it on release.
    fn drag_to_reorder(&mut self, ui: &egui::Ui, cards: &[Rect]) {
        let Some(id) = self.dragging_clip_id else {
            return;
        };
        let released = ui.input(|i| i.pointer.any_released());
        if released {
            self.dragging_clip_id = None;
        }
        let Some(pos) = ui.input(|i| i.pointer.latest_pos()) else {
            return;
        };
        let nearest = cards
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| (pos.y - r.center().y).abs() as i32);
        let (Some(from), Some((to, target))) =
            (self.clips.iter().position(|c| c.id == id), nearest)
        else {
            return;
        };
        if to == from {
            return;
        }
        let y = if to < from {
            target.top() - 2.0
        } else {
            target.bottom() + 2.0
        };
        ui.painter().line_segment(
            [Pos2::new(target.left(), y), Pos2::new(target.right(), y)],
            Stroke::new(2.5, ui.visuals().selection.stroke.color),
        );
        if released {
            let moved = self.clips.remove(from);
            self.clips.insert(to, moved);
            self.sync_gif_settings_to_engine();
            self.show_toast(format!("Moved clip to position {}", to + 1));
        }
    }
}

fn empty_hint(ui: &mut egui::Ui) {
    Frame::group(ui.style()).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            ui.weak(
                "Press the blue + button to start a clip,\n\
                 or use Auto cut for the whole video.\n\
                 For a custom range, mark the start with I and the end with O.",
            );
            ui.add_space(12.0);
        });
    });
}
