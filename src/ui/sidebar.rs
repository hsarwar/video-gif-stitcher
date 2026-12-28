use eframe::egui::{
    self, Align, Color32, Frame, Layout, Panel, RichText, ScrollArea, Sense, Stroke, Vec2,
};

use crate::state::{LoopMode, QualityPreset, parse_time_input, total_clip_duration};
use crate::ui::StitcherApp;

impl StitcherApp {
    pub fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        Panel::right("sidebar")
            .exact_size(360.0)
            .resizable(false)
            .show(ui, |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    // --- MARKED CLIPS ---
                    let total = total_clip_duration(&self.clips);
                    ui.horizontal(|ui| {
                        ui.strong(format!("Marked Clips ({})", self.clips.len()));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.weak(format!("{total:.1}s total"));
                        });
                    });
                    ui.add_space(6.0);

                    // Manual add range form
                    Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let s_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.add_start_text)
                                    .desired_width(105.0)
                                    .hint_text("Start (1:12)"),
                            );
                            ui.label("–");
                            let e_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.add_end_text)
                                    .desired_width(105.0)
                                    .hint_text("End (1:18)"),
                            );
                            let submitted_enter = (s_resp.lost_focus() || e_resp.lost_focus())
                                && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let clicked_add = ui
                                .add_enabled(self.meta.is_some(), egui::Button::new("+ Add"))
                                .clicked();

                            if (clicked_add || submitted_enter) && self.meta.is_some() {
                                let dur = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
                                match (
                                    parse_time_input(&self.add_start_text),
                                    parse_time_input(&self.add_end_text),
                                ) {
                                    (Some(s), Some(e)) => {
                                        if s < 0.0 || e > dur || e <= s {
                                            self.form_msg =
                                                format!("Range must be 0 – {dur:.1}s (end > start).");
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

                    if !self.form_msg.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, &self.form_msg);
                    }
                    ui.add_space(6.0);

                    // Clip list
                    if self.clips.is_empty() {
                        Frame::group(ui.style()).show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(8.0);
                                ui.weak(
                                    "No clips yet.\nEnter a range above, or press I and O while scrubbing.",
                                );
                                ui.add_space(8.0);
                            });
                        });
                    } else {
                        let mut action_jump: Option<u64> = None;
                        let mut action_remove: Option<u64> = None;
                        let mut action_apply: Option<(u64, f64, f64)> = None;
                        let mut reorder: Option<(usize, usize)> = None;
                        let dur = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
                        let pointer_pos = ui.input(|i| i.pointer.latest_pos());
                        let pointer_released = ui.input(|i| i.pointer.any_released());
                        let mut card_rects: Vec<(usize, egui::Rect)> = Vec::new();
                        let clip_count = self.clips.len();

                        for idx in 0..clip_count {
                            let clip = self.clips[idx].clone();
                            let is_selected = self.selected_clip_id == Some(clip.id);
                            let entry = self.edit_buffers.entry(clip.id).or_insert_with(|| {
                                (format!("{:.1}s", clip.start), format!("{:.1}s", clip.end))
                            });

                            let mut frame = Frame::group(ui.style());
                            if is_selected {
                                frame = frame.stroke(Stroke::new(1.5, clip.color));
                            }

                            let resp = frame
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let handle = ui
                                            .add(
                                                egui::Button::new(RichText::new("⋮⋮").weak())
                                                    .frame(false)
                                                    .sense(Sense::click_and_drag()),
                                            )
                                            .on_hover_text("Drag up/down to reorder clip");
                                        if handle.drag_started() {
                                            self.dragging_clip_id = Some(clip.id);
                                        }
                                        if handle.hovered() || self.dragging_clip_id == Some(clip.id) {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                        }

                                        let (dot_r, _) =
                                            ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                        ui.painter()
                                            .circle_filled(dot_r.center(), 4.0, clip.color);

                                        if ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(format!(
                                                        "Clip {} · {:.1}s",
                                                        idx + 1,
                                                        clip.duration()
                                                    ))
                                                    .strong(),
                                                )
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_text("Click to jump to this clip")
                                            .clicked()
                                        {
                                            action_jump = Some(clip.id);
                                        }

                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui
                                                .small_button("Remove")
                                                .on_hover_text("Delete this clip")
                                                .clicked()
                                            {
                                                action_remove = Some(clip.id);
                                            }
                                            if ui
                                                .small_button("Jump")
                                                .on_hover_text("Jump playhead to clip start")
                                                .clicked()
                                            {
                                                action_jump = Some(clip.id);
                                            }
                                        });
                                    });

                                    ui.horizontal(|ui| {
                                        ui.weak("Start");
                                        let s_ed = ui.add(
                                            egui::TextEdit::singleline(&mut entry.0)
                                                .desired_width(92.0)
                                                .font(egui::TextStyle::Monospace),
                                        );
                                        ui.weak("→");
                                        ui.weak("End");
                                        let e_ed = ui.add(
                                            egui::TextEdit::singleline(&mut entry.1)
                                                .desired_width(92.0)
                                                .font(egui::TextStyle::Monospace),
                                        );

                                        let commit = (s_ed.lost_focus() || e_ed.lost_focus())
                                            && !s_ed.has_focus()
                                            && !e_ed.has_focus();
                                        if commit {
                                            if let (Some(s), Some(e)) = (
                                                parse_time_input(&entry.0),
                                                parse_time_input(&entry.1),
                                            ) {
                                                if s >= 0.0 && e <= dur && e - s >= 0.2 {
                                                    action_apply = Some((
                                                        clip.id,
                                                        (s * 10.0).round() / 10.0,
                                                        (e * 10.0).round() / 10.0,
                                                    ));
                                                } else {
                                                    entry.0 = format!("{:.1}s", clip.start);
                                                    entry.1 = format!("{:.1}s", clip.end);
                                                }
                                            } else {
                                                entry.0 = format!("{:.1}s", clip.start);
                                                entry.1 = format!("{:.1}s", clip.end);
                                            }
                                        }
                                    });
                                })
                                .response;

                            card_rects.push((idx, resp.rect));
                            ui.add_space(4.0);
                        }

                        if let Some(drag_id) = self.dragging_clip_id {
                            if let Some(pos) = pointer_pos {
                                if let Some(from_idx) =
                                    self.clips.iter().position(|c| c.id == drag_id)
                                {
                                    // Find nearest card slot by Y center so dropping between cards works cleanly.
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
                        if let Some(id) = action_jump {
                            self.jump_to_clip(id);
                        }
                        if let Some(id) = action_remove {
                            self.remove_clip(id);
                        }
                        if let Some((id, s, e)) = action_apply {
                            if let Some(c) = self.clips.iter_mut().find(|c| c.id == id) {
                                c.start = s;
                                c.end = e;
                                self.edit_buffers
                                    .insert(id, (format!("{s:.1}s"), format!("{e:.1}s")));
                                self.jump_to_time(s);
                                self.sync_gif_settings_to_engine();
                            }
                        }
                    }

                    ui.horizontal(|ui| {
                        ui.weak("Drag ⋮⋮ to reorder final GIF");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !self.clips.is_empty() && ui.small_button("Clear all").clicked() {
                                self.clips.clear();
                                self.edit_buffers.clear();
                                self.selected_clip_id = None;
                                self.playing = false;
                                self.engine.pause();
                                self.show_toast("Cleared all clips");
                            }
                        });
                    });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // --- GIF OUTPUT SETTINGS ---
                    ui.strong("GIF Output Settings");
                    ui.add_space(6.0);

                    ui.columns(2, |cols| {
                        cols[0].vertical(|ui| {
                            ui.label("Width");
                            let cur_label = match self.settings.width {
                                0 => "Original".to_string(),
                                w => format!("{w} px"),
                            };
                            egui::ComboBox::from_id_salt("gif_width")
                                .selected_text(cur_label)
                                .width(ui.available_width())
                                .show_ui(ui, |ui| {
                                    for (val, label) in [
                                        (480, "480 px"),
                                        (640, "640 px"),
                                        (720, "720 px"),
                                        (0, "Original"),
                                    ] {
                                        ui.selectable_value(&mut self.settings.width, val, label);
                                    }
                                });
                        });

                        cols[1].vertical(|ui| {
                            ui.label("Frame Rate");
                            egui::ComboBox::from_id_salt("gif_fps")
                                .selected_text(format!("{} fps", self.settings.fps))
                                .width(ui.available_width())
                                .show_ui(ui, |ui| {
                                    for fps in [10u32, 15, 24] {
                                        if ui
                                            .selectable_value(
                                                &mut self.settings.fps,
                                                fps,
                                                format!("{fps} fps"),
                                            )
                                            .changed()
                                        {
                                            self.sync_gif_settings_to_engine();
                                        }
                                    }
                                });
                        });
                    });

                    ui.add_space(6.0);
                    ui.label("Playback Loop");
                    let loop_changed = ui
                        .horizontal(|ui| {
                            let mut changed = false;
                            for (val, label) in [
                                (LoopMode::Forever, "Forever"),
                                (LoopMode::PingPong, "Ping-Pong"),
                                (LoopMode::Once, "Once"),
                            ] {
                                if ui
                                    .selectable_value(&mut self.settings.loop_mode, val, label)
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                            changed
                        })
                        .inner;
                    if loop_changed {
                        self.sync_gif_settings_to_engine();
                    }

                    ui.add_space(6.0);
                    ui.label("Quality / File Size");
                    ui.horizontal(|ui| {
                        for (val, label) in [
                            (QualityPreset::Compact, "Compact"),
                            (QualityPreset::Balanced, "Balanced"),
                            (QualityPreset::High, "High"),
                        ] {
                            ui.selectable_value(&mut self.settings.quality, val, label);
                        }
                    });

                    ui.add_space(8.0);
                    let (src_w, src_h) = self
                        .meta
                        .as_ref()
                        .map(|m| (m.width, m.height))
                        .unwrap_or((1920, 1080));
                    let (w, h, frames, mb) = self.settings.estimate(&self.clips, src_w, src_h);
                    let warn_col = ui.visuals().warn_fg_color;
                    Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.weak("Estimated GIF Output (varies with motion)");
                                ui.monospace(format!("{w}×{h} · {frames} frames"));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let est_text = if frames == 0 {
                                    "0.0 MB".into()
                                } else {
                                    let low = (mb * 0.75).max(0.1);
                                    let high = mb * 1.25;
                                    format!("~{low:.1}–{high:.1} MB")
                                };
                                ui.colored_label(
                                    warn_col,
                                    RichText::new(est_text).monospace().strong(),
                                );
                            });
                        });
                    });

                    // Silence unused import warning if any future tweak swaps Color32 usage
                    let _ = Color32::TRANSPARENT;
                });
            });
    }
}
