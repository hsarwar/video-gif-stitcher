use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, Panel, RichText, ScrollArea, Sense,
    Stroke, Vec2,
};

use crate::state::{
    ACCENT, AMBER, BG_ELEVATED, BG_INPUT, BG_PANEL, BORDER, BORDER_SUBTLE, ERROR_RED, LoopMode,
    QualityPreset, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, parse_time_input, total_clip_duration,
    with_alpha,
};
use crate::ui::StitcherApp;

impl StitcherApp {
    pub fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        Panel::right("sidebar")
            .exact_size(368.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .outer_margin(Margin {
                        left: 5,
                        right: 10,
                        top: 5,
                        bottom: 5,
                    }),
            )
            .show(ui, |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    // --- MARKED CLIPS SECTION ---
                    Frame::new().inner_margin(Margin::same(14)).show(ui, |ui| {
                        let total = total_clip_duration(&self.clips);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("MARKED CLIPS ({})", self.clips.len()))
                                    .size(11.0)
                                    .strong()
                                    .color(TEXT_SECONDARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{total:.1}s total"))
                                        .monospace()
                                        .size(11.0)
                                        .color(TEXT_MUTED),
                                );
                            });
                        });
                        ui.add_space(10.0);

                        // Manual add range form
                        Frame::new()
                            .fill(BG_INPUT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let s_resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.add_start_text)
                                            .desired_width(110.0)
                                            .hint_text("Start (e.g. 1:12)"),
                                    );
                                    ui.label(RichText::new("–").color(TEXT_MUTED));
                                    let e_resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.add_end_text)
                                            .desired_width(110.0)
                                            .hint_text("End (e.g. 1:18)"),
                                    );
                                    let submitted_enter = (s_resp.lost_focus()
                                        || e_resp.lost_focus())
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    let clicked_add = ui
                                        .add_enabled(
                                            self.meta.is_some(),
                                            egui::Button::new(
                                                RichText::new("+ Add")
                                                    .size(12.0)
                                                    .color(Color32::WHITE)
                                                    .strong(),
                                            )
                                            .fill(ACCENT)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(CornerRadius::same(6)),
                                        )
                                        .clicked();

                                    if (clicked_add || submitted_enter) && self.meta.is_some() {
                                        let dur = self
                                            .meta
                                            .as_ref()
                                            .map(|m| m.duration)
                                            .unwrap_or(0.0);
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

                        if !self.form_msg.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(&self.form_msg)
                                    .size(11.0)
                                    .color(ERROR_RED),
                            );
                        }
                        ui.add_space(10.0);

                        // Clip list
                        if self.clips.is_empty() {
                            Frame::new()
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(1.0, BORDER))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(14, 18))
                                .show(ui, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new(
                                                "No clips yet.\nEnter a range above, or press I and O while scrubbing.",
                                            )
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                        );
                                    });
                                });
                        } else {
                            let mut action_jump: Option<u64> = None;
                            let mut action_remove: Option<u64> = None;
                            let mut action_apply: Option<(u64, f64, f64)> = None;
                            let mut reorder: Option<(usize, usize)> = None;
                            let dur = self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0);
                            let pointer_pos = ui.input(|i| i.pointer.hover_pos());
                            let pointer_released = ui.input(|i| i.pointer.any_released());
                            let mut card_rects: Vec<(usize, egui::Rect)> = Vec::new();

                            let clip_count = self.clips.len();
                            for idx in 0..clip_count {
                                let clip = self.clips[idx].clone();
                                let is_selected = self.selected_clip_id == Some(clip.id);
                                let is_dragging = self.dragging_clip_id == Some(clip.id);
                                let entry = self.edit_buffers.entry(clip.id).or_insert_with(|| {
                                    (format!("{:.1}s", clip.start), format!("{:.1}s", clip.end))
                                });

                                let card_bg = if is_dragging {
                                    with_alpha(BG_ELEVATED, 120)
                                } else if is_selected {
                                    Color32::from_rgb(0x23, 0x28, 0x37)
                                } else {
                                    BG_ELEVATED
                                };
                                let card_border = if is_selected { clip.color } else { BORDER };

                                let resp = Frame::new()
                                    .fill(card_bg)
                                    .stroke(Stroke::new(1.0, card_border))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(10, 9))
                                    .show(ui, |ui| {
                                        // Top row
                                        ui.horizontal(|ui| {
                                            let handle = ui.add(
                                                egui::Label::new(
                                                    RichText::new("⋮⋮")
                                                        .color(TEXT_MUTED)
                                                        .size(13.0),
                                                )
                                                .sense(Sense::drag()),
                                            );
                                            if handle.drag_started() {
                                                self.dragging_clip_id = Some(clip.id);
                                            }
                                            if handle.hovered() {
                                                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                                            }

                                            let (dot_r, _) = ui.allocate_exact_size(
                                                Vec2::splat(7.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().circle_filled(
                                                dot_r.center(),
                                                3.5,
                                                clip.color,
                                            );

                                            ui.label(
                                                RichText::new(format!("Clip {}", idx + 1))
                                                    .strong()
                                                    .size(12.5)
                                                    .color(TEXT_PRIMARY),
                                            );
                                            Frame::new()
                                                .fill(with_alpha(Color32::WHITE, 16))
                                                .corner_radius(CornerRadius::same(255))
                                                .inner_margin(Margin::symmetric(6, 1))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{:.1}s",
                                                            clip.duration()
                                                        ))
                                                        .monospace()
                                                        .size(10.5)
                                                        .color(TEXT_SECONDARY),
                                                    );
                                                });

                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("✕")
                                                                    .size(11.5)
                                                                    .color(TEXT_SECONDARY),
                                                            )
                                                            .fill(Color32::TRANSPARENT)
                                                            .stroke(Stroke::NONE),
                                                        )
                                                        .on_hover_text("Remove clip")
                                                        .clicked()
                                                    {
                                                        action_remove = Some(clip.id);
                                                    }
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("↗")
                                                                    .size(12.0)
                                                                    .color(TEXT_SECONDARY),
                                                            )
                                                            .fill(Color32::TRANSPARENT)
                                                            .stroke(Stroke::NONE),
                                                        )
                                                        .on_hover_text("Jump to clip")
                                                        .clicked()
                                                    {
                                                        action_jump = Some(clip.id);
                                                    }
                                                },
                                            );
                                        });

                                        ui.add_space(5.0);

                                        // Inline Start / End edits
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("START")
                                                    .size(9.5)
                                                    .color(TEXT_MUTED),
                                            );
                                            let s_ed = ui.add(
                                                egui::TextEdit::singleline(&mut entry.0)
                                                    .desired_width(96.0)
                                                    .font(egui::TextStyle::Monospace),
                                            );
                                            ui.label(RichText::new("→").color(TEXT_MUTED));
                                            ui.label(
                                                RichText::new("END")
                                                    .size(9.5)
                                                    .color(TEXT_MUTED),
                                            );
                                            let e_ed = ui.add(
                                                egui::TextEdit::singleline(&mut entry.1)
                                                    .desired_width(96.0)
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

                                // Left colored accent stripe
                                let rect = resp.rect;
                                ui.painter().line_segment(
                                    [
                                        egui::Pos2::new(rect.left() + 1.5, rect.top() + 3.0),
                                        egui::Pos2::new(rect.left() + 1.5, rect.bottom() - 3.0),
                                    ],
                                    Stroke::new(3.0, clip.color),
                                );
                                card_rects.push((idx, rect));

                                if resp.interact(Sense::click()).clicked() {
                                    action_jump = Some(clip.id);
                                }
                                ui.add_space(7.0);
                            }

                            // Handle drag-to-reorder drop indicator & release
                            if let Some(drag_id) = self.dragging_clip_id {
                                if let Some(pos) = pointer_pos {
                                    if let Some(from_idx) =
                                        self.clips.iter().position(|c| c.id == drag_id)
                                    {
                                        if let Some((to_idx, target_rect)) = card_rects
                                            .iter()
                                            .find(|(_, r)| pos.y >= r.top() && pos.y <= r.bottom())
                                        {
                                            if *to_idx != from_idx {
                                                let y = if *to_idx < from_idx {
                                                    target_rect.top() - 2.0
                                                } else {
                                                    target_rect.bottom() + 2.0
                                                };
                                                ui.painter().line_segment(
                                                    [
                                                        egui::Pos2::new(target_rect.left(), y),
                                                        egui::Pos2::new(target_rect.right(), y),
                                                    ],
                                                    Stroke::new(2.0, Color32::WHITE),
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

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Drag ⋮⋮ to reorder final GIF")
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if !self.clips.is_empty() {
                                    let clr = ui.add(
                                        egui::Button::new(
                                            RichText::new("Clear all")
                                                .size(11.0)
                                                .color(TEXT_MUTED),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE),
                                    );
                                    if clr.clicked() {
                                        self.clips.clear();
                                        self.edit_buffers.clear();
                                        self.selected_clip_id = None;
                                        self.playing = false;
                                        self.engine.pause();
                                        self.show_toast("Cleared all clips");
                                    }
                                }
                            });
                        });
                    });

                    // Section divider
                    let div = ui.available_rect_before_wrap();
                    ui.painter().line_segment(
                        [div.left_top(), div.right_top()],
                        Stroke::new(1.0, BORDER_SUBTLE),
                    );

                    // --- GIF OUTPUT SETTINGS SECTION ---
                    Frame::new().inner_margin(Margin::same(14)).show(ui, |ui| {
                        ui.label(
                            RichText::new("GIF OUTPUT SETTINGS")
                                .size(11.0)
                                .strong()
                                .color(TEXT_SECONDARY),
                        );
                        ui.add_space(10.0);

                        ui.columns(2, |cols| {
                            cols[0].vertical(|ui| {
                                ui.label(RichText::new("Width").size(11.0).color(TEXT_SECONDARY));
                                ui.add_space(3.0);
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
                                ui.label(
                                    RichText::new("Frame Rate").size(11.0).color(TEXT_SECONDARY),
                                );
                                ui.add_space(3.0);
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

                        ui.add_space(10.0);
                        ui.label(RichText::new("Playback Loop").size(11.0).color(TEXT_SECONDARY));
                        ui.add_space(3.0);
                        let loop_changed = segmented_control(
                            ui,
                            &mut self.settings.loop_mode,
                            &[
                                (LoopMode::Forever, "Forever"),
                                (LoopMode::PingPong, "Ping-Pong"),
                                (LoopMode::Once, "Once"),
                            ],
                        );
                        if loop_changed {
                            self.sync_gif_settings_to_engine();
                        }

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("Quality / File Size")
                                .size(11.0)
                                .color(TEXT_SECONDARY),
                        );
                        ui.add_space(3.0);
                        segmented_control(
                            ui,
                            &mut self.settings.quality,
                            &[
                                (QualityPreset::Compact, "Compact"),
                                (QualityPreset::Balanced, "Balanced"),
                                (QualityPreset::High, "High"),
                            ],
                        );

                        ui.add_space(12.0);
                        let (src_w, src_h) = self
                            .meta
                            .as_ref()
                            .map(|m| (m.width, m.height))
                            .unwrap_or((1920, 1080));
                        let (w, h, frames, mb) = self.settings.estimate(&self.clips, src_w, src_h);
                        Frame::new()
                            .fill(BG_INPUT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(11, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new("Estimated GIF Output")
                                                .size(10.5)
                                                .color(TEXT_MUTED),
                                        );
                                        ui.label(
                                            RichText::new(format!("{w}×{h} · {frames} frames"))
                                                .monospace()
                                                .strong()
                                                .size(12.0)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(if frames == 0 {
                                                "0.0 MB".into()
                                            } else {
                                                format!("~{mb:.1} MB")
                                            })
                                            .monospace()
                                            .strong()
                                            .size(12.5)
                                            .color(AMBER),
                                        );
                                    });
                                });
                            });
                    });
                });
            });
    }
}

fn segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    Frame::new()
        .fill(BG_INPUT)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.columns(options.len(), |cols| {
                for (i, (opt, label)) in options.iter().enumerate() {
                    let active = *value == *opt;
                    let btn = egui::Button::new(
                        RichText::new(*label)
                            .size(11.5)
                            .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY })
                            .strong(),
                    )
                    .fill(if active {
                        BG_ELEVATED
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(4))
                    .min_size(Vec2::new(cols[i].available_width(), 24.0));
                    if cols[i].add(btn).clicked() && !active {
                        *value = *opt;
                        changed = true;
                    }
                }
            });
        });
    changed
}
