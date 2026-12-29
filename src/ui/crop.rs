use super::{StitcherApp, primary_button};
use crate::state::{Crop, PreviewMode};
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};

const RATIOS: [(&str, u32, u32); 5] = [
    ("Freeform", 0, 0),
    ("1:1", 1, 1),
    ("16:9", 16, 9),
    ("4:3", 4, 3),
    ("9:16", 9, 16),
];

#[derive(Clone, Copy)]
enum Drag {
    Move(Crop, Pos2),
    Resize(Pos2),
}

pub(super) struct Editor {
    draft: Crop,
    ratio: usize,
    drag: Option<Drag>,
    // Using clip playback for framing should not move the editor's cursor.
    return_to: (PreviewMode, f64, f64, Option<u64>),
}

impl Editor {
    fn resize(&mut self, full: Crop, w: u32, h: u32, by_width: bool) {
        let (_, rw, rh) = RATIOS[self.ratio];
        let (w, h) = if rw == 0 {
            (w.clamp(2, full.w), h.clamp(2, full.h))
        } else {
            let count = if by_width {
                w as f32 / rw as f32
            } else {
                h as f32 / rh as f32
            };
            let fit = (full.w / rw).min(full.h / rh);
            if fit * rw.min(rh) < 2 {
                return;
            }
            let n = (count.round() as u32).clamp(if rw == 1 { 2 } else { 1 }, fit);
            (n * rw, n * rh)
        };
        let c = self.draft;
        let x = (c.x + c.w / 2).saturating_sub(w / 2).min(full.w - w);
        let y = (c.y + c.h / 2).saturating_sub(h / 2).min(full.h - h);
        self.draft = Crop { x, y, w, h };
    }

    fn update_drag(&mut self, full: Crop, p: Pos2) {
        match self.drag {
            Some(Drag::Move(c, origin)) => {
                self.draft.x = (c.x as f32 + p.x - origin.x)
                    .round()
                    .clamp(0.0, (full.w - c.w) as f32) as u32;
                self.draft.y = (c.y as f32 + p.y - origin.y)
                    .round()
                    .clamp(0.0, (full.h - c.h) as f32) as u32;
            }
            Some(Drag::Resize(anchor)) => {
                let ax = anchor.x as u32;
                let ay = anchor.y as u32;
                let max_w = if p.x < anchor.x { ax } else { full.w - ax };
                let max_h = if p.y < anchor.y { ay } else { full.h - ay };
                if max_w < 2 || max_h < 2 {
                    return;
                }
                let mut w = ((p.x - anchor.x).abs().round() as u32).clamp(2, max_w);
                let mut h = ((p.y - anchor.y).abs().round() as u32).clamp(2, max_h);
                let (_, rw, rh) = RATIOS[self.ratio];
                if rw > 0 {
                    let n = (w as f32 / rw as f32).max(h as f32 / rh as f32).round() as u32;
                    let n = n.max(2).min(max_w / rw).min(max_h / rh);
                    if n * rw.min(rh) < 2 {
                        return;
                    }
                    (w, h) = (n * rw, n * rh);
                }
                let x = if p.x < anchor.x { ax - w } else { ax };
                let y = if p.y < anchor.y { ay - h } else { ay };
                self.draft = Crop { x, y, w, h };
            }
            None => {}
        }
    }

    fn overlay(&mut self, ui: &mut egui::Ui, response: &egui::Response, full: Crop) {
        let frame = response.rect;
        let scale = frame.width() / full.w as f32;
        let pixels = |p: Pos2| {
            let d = (frame.clamp(p) - frame.min) / scale;
            Pos2::new(
                d.x.round().clamp(0.0, full.w as f32),
                d.y.round().clamp(0.0, full.h as f32),
            )
        };
        let screen = |c: Crop| {
            Rect::from_min_size(
                frame.min + Vec2::new(c.x as f32, c.y as f32) * scale,
                Vec2::new(c.w as f32, c.h as f32) * scale,
            )
        };
        let bounds = screen(self.draft);
        let corners = |r: Rect| {
            [
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
            ]
        };
        let hit = |p: Pos2| corners(bounds).iter().position(|v| v.distance(p) <= 11.0);
        if response.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
        {
            self.drag = Some(if let Some(i) = hit(p) {
                Drag::Resize(pixels(corners(bounds)[(i + 2) % 4]))
            } else if self.draft != full && bounds.contains(p) {
                Drag::Move(self.draft, pixels(p))
            } else {
                Drag::Resize(pixels(p))
            });
        }
        if (response.dragged() || response.drag_stopped())
            && let Some(p) = response.interact_pointer_pos()
        {
            self.update_drag(full, pixels(p));
        }
        if response.drag_stopped() {
            self.drag = None;
        }
        if let Some(p) = response.hover_pos() {
            ui.ctx().set_cursor_icon(match hit(p) {
                Some(0 | 2) => egui::CursorIcon::ResizeNwSe,
                Some(_) => egui::CursorIcon::ResizeNeSw,
                None if bounds.contains(p) && self.draft != full => egui::CursorIcon::Move,
                None => egui::CursorIcon::Crosshair,
            });
        }
        let r = screen(self.draft);
        let pen = ui.painter();
        for (a, b) in [
            (frame.min, Pos2::new(frame.right(), r.top())),
            (Pos2::new(frame.left(), r.bottom()), frame.max),
            (Pos2::new(frame.left(), r.top()), r.left_bottom()),
            (r.right_top(), Pos2::new(frame.right(), r.bottom())),
        ] {
            pen.rect_filled(
                Rect::from_min_max(a, b),
                0.0,
                Color32::from_black_alpha(172),
            );
        }
        pen.rect_stroke(
            r,
            0.0,
            Stroke::new(2.0, Color32::WHITE),
            egui::StrokeKind::Inside,
        );
        for p in corners(r) {
            pen.circle(p, 5.0, Color32::WHITE, Stroke::new(1.0, Color32::BLACK));
        }
    }
}

impl StitcherApp {
    pub(super) fn begin_crop(&mut self) {
        if let Some(meta) = &self.meta {
            let full = Crop::full(meta.width, meta.height);
            if !full.valid(meta.width, meta.height) {
                return;
            }
            self.crop_editor = Some(Editor {
                draft: self.settings.crop.unwrap_or(full),
                return_to: (
                    self.mode,
                    self.current_time,
                    self.gif_time,
                    self.selected_clip_id,
                ),
                ratio: 0,
                drag: None,
            });
            if self.mode != PreviewMode::Gif {
                self.set_mode(PreviewMode::Gif);
            }
        }
    }

    pub(super) fn render_crop_editor(&mut self, ui: &mut egui::Ui, height: f32) {
        let Some(meta) = &self.meta else {
            self.crop_editor = None;
            return;
        };
        let full = Crop::full(meta.width, meta.height);
        let Some(mut editor) = self.crop_editor.take() else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;
        ui.scope(|ui| {
            let width = ui.available_width();
            ui.weak("Drag to crop all clips. Move the selection or drag a corner to resize it.");
            ui.horizontal(|ui| {
                for (i, (label, rw, rh)) in RATIOS.into_iter().enumerate() {
                    if ui.selectable_label(editor.ratio == i, label).clicked() {
                        editor.ratio = i;
                        let c = editor.draft;
                        if rw != 0 {
                            editor.resize(full, c.w, c.h, c.w * rh <= c.h * rw);
                        }
                    }
                }
                ui.separator();
                ui.label("Width");
                let mut w = editor.draft.w;
                let mut h = editor.draft.h;
                let change_w = ui
                    .add(egui::DragValue::new(&mut w).range(2..=full.w).suffix(" px"))
                    .changed();
                ui.label("Height");
                let change_h = ui
                    .add(egui::DragValue::new(&mut h).range(2..=full.h).suffix(" px"))
                    .changed();
                if change_w || change_h {
                    editor.resize(full, w, h, change_w);
                }
            });
            ui.add_space(4.0);
            let scale = ((width - 16.0) / full.w as f32).min((height - 16.0) / full.h as f32);
            let size = Vec2::new(full.w as f32, full.h as f32) * scale;
            let (area, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
            let frame = Rect::from_center_size(area.center(), size);
            ui.painter().rect_filled(area, 4.0, Color32::from_gray(12));
            if let Some(tex) = &self.preview_tex {
                ui.painter().image(
                    tex.id(),
                    frame,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            let resp = ui.interact(frame, ui.scope_id().with("crop_frame"), Sense::drag());
            editor.overlay(ui, &resp, full);
            ui.horizontal(|ui| {
                if ui
                    .button(if self.playing {
                        "Pause"
                    } else {
                        "Play sequence"
                    })
                    .clicked()
                {
                    self.toggle_play();
                }
                if let Some(progress) = self.gif_caching_progress {
                    ui.weak(format!("Preparing {:.0}%", progress * 100.0));
                }
                let mut draft = self.settings;
                draft.crop = Some(editor.draft);
                let (w, h) = draft.resolved_dims(full.w, full.h);
                ui.monospace(format!(
                    "Crop {}×{}   ·   Output {w}×{h}",
                    editor.draft.w, editor.draft.h
                ));
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Reset crop").clicked() {
                    editor.draft = full;
                    editor.ratio = 0;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    apply = ui.add(primary_button("Apply")).clicked();
                    cancel = ui.button("Cancel").clicked()
                        || ui.input(|i| i.key_pressed(egui::Key::Escape));
                });
            });
        });
        if apply {
            self.settings.crop = (editor.draft != full).then_some(editor.draft);
        }
        if !(apply || cancel) {
            self.crop_editor = Some(editor);
        } else {
            self.pause_for_edit();
            let (mode, time, sequence, selected) = editor.return_to;
            self.mode = mode;
            self.gif_time = sequence;
            self.selected_clip_id = selected;
            self.jump_to_time(time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aspect_ratios_moving_and_bounds() {
        let full = Crop::full(1920, 1080);
        let mut e = Editor {
            draft: full,
            return_to: (PreviewMode::Source, 0.0, 0.0, None),
            ratio: 0,
            drag: Some(Drag::Resize(Pos2::new(30.0, 100.0))),
        };
        e.update_drag(full, Pos2::new(430.0, 300.0));
        assert_eq!(
            e.draft,
            Crop {
                x: 30,
                y: 100,
                w: 400,
                h: 200
            }
        );
        e.drag = Some(Drag::Move(e.draft, Pos2::new(60.0, 140.0)));
        e.update_drag(full, Pos2::new(1900.0, 1000.0));
        assert_eq!(
            e.draft,
            Crop {
                x: 1520,
                y: 880,
                w: 400,
                h: 200
            }
        );
        e.resize(full, 501, 209, true);
        assert_eq!((e.draft.w, e.draft.h), (501, 209));
        for (index, (_, w, h)) in RATIOS.into_iter().enumerate().skip(1) {
            e.ratio = index;
            e.resize(full, 1500, 900, true);
            assert_eq!(e.draft.w * h, e.draft.h * w);
            assert!(e.draft.valid(full.w, full.h));
            e.drag = Some(Drag::Resize(Pos2::new(1200.0, 730.0)));
            e.update_drag(full, Pos2::new(115.0, 2.0));
            assert_eq!(e.draft.w * h, e.draft.h * w);
            assert!(e.draft.valid(full.w, full.h));
        }
    }
}
