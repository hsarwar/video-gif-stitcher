use eframe::egui::{self, Pos2, Sense, Stroke, Vec2};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Icon {
    Previous,
    Play,
    Pause,
    Next,
    Grip,
    Trash,
    Jump,
    Sun,
    Moon,
    Restart,
    Start,
    End,
}

pub(super) fn button(ui: &mut egui::Ui, enabled: bool, icon: Icon, tip: &str) -> egui::Response {
    paint_button(ui, enabled, icon, tip, false)
}

pub(super) fn cut_button(
    ui: &mut egui::Ui,
    enabled: bool,
    start: bool,
    marked: bool,
) -> egui::Response {
    let (icon, tip) = if start {
        (Icon::Start, "Mark clip start [I]")
    } else {
        (Icon::End, "Mark clip end [O]")
    };
    paint_button(ui, enabled, icon, tip, marked).on_disabled_hover_text(tip)
}

fn scissors(painter: &egui::Painter, center: Pos2, stroke: Stroke) {
    for d in [-1.0, 1.0] {
        painter.circle_stroke(center + Vec2::new(4.0 * d, 5.0), 2.5, stroke);
        painter.line_segment(
            [
                center + Vec2::new(2.6 * d, 3.0),
                center + Vec2::new(-5.6 * d, -7.5),
            ],
            stroke,
        );
    }
}

/// Small mark at the top right of the scissors.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Badge {
    /// Cuts the length typed beside it.
    Length,
    /// Cuts the whole video by itself.
    Auto,
}

pub(super) fn scissor_button(
    ui: &mut egui::Ui,
    enabled: bool,
    primary: bool,
    badge: Badge,
    label: &str,
) -> egui::Response {
    ui.add_enabled(enabled, |ui: &mut egui::Ui| {
        let id = egui::IdSalt::new("scissors");
        let mut text = egui::RichText::new(label);
        if primary {
            text = text.strong().color(egui::Color32::WHITE);
        }
        let mut button = egui::Button::new((egui::Atom::custom(id, Vec2::new(23.0, 18.0)), text));
        if primary {
            button = button.fill(super::PRIMARY_FILL);
        }
        let result = button.min_size(Vec2::new(0.0, 30.0)).gap(5.0).atom_ui(ui);
        if let Some(rect) = result.rect(id) {
            let color = if primary {
                egui::Color32::WHITE
            } else {
                ui.style().interact(&result.response).fg_stroke.color
            };
            let pen = ui.painter();
            let p = |x, y| rect.center() + Vec2::new(x, y);
            scissors(pen, p(-4.0, 1.0), Stroke::new(1.6, color));
            match badge {
                Badge::Length => {
                    pen.text(
                        p(7.5, -5.5),
                        egui::Align2::CENTER_CENTER,
                        "n",
                        egui::FontId::monospace(12.0),
                        color,
                    );
                }
                Badge::Auto => {
                    // A bolt is not convex, so draw its two halves.
                    for half in [
                        [p(9.5, -10.0), p(3.8, -3.6), p(7.6, -3.6)],
                        [p(7.0, -5.6), p(11.2, -5.6), p(5.6, 1.4)],
                    ] {
                        pen.add(egui::Shape::convex_polygon(
                            half.to_vec(),
                            color,
                            Stroke::NONE,
                        ));
                    }
                }
            }
        }
        result.response
    })
}

/// Stacked up and down arrows. Returns 1 for up and -1 for down.
pub(super) fn stepper(ui: &mut egui::Ui, what: &str) -> i32 {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 28.0), Sense::hover());
    let (top, bottom) = rect.split_top_bottom_at_y(rect.center().y);
    let mut step = 0;
    for (half, dir, name) in [(top, 1, "Increase"), (bottom, -1, "Decrease")] {
        let tip = format!("{name} {what}");
        let response = ui.interact(half, ui.scope_id().with(&tip), Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &tip));
        let look = ui.style().interact(&response);
        ui.painter()
            .rect_filled(half.shrink(0.5), 3.0, look.weak_bg_fill);
        let up = -dir as f32;
        let p = |x, y| half.center() + Vec2::new(x, y * up);
        ui.painter().add(egui::Shape::convex_polygon(
            vec![p(-4.0, -2.2), p(4.0, -2.2), p(0.0, 2.6)],
            look.fg_stroke.color,
            Stroke::NONE,
        ));
        if response.clicked() {
            step = dir;
        }
        response.on_hover_text(tip);
    }
    step
}

fn paint_button(
    ui: &mut egui::Ui,
    enabled: bool,
    icon: Icon,
    tip: &str,
    selected: bool,
) -> egui::Response {
    let cut = matches!(icon, Icon::Start | Icon::End);
    let drag = icon == Icon::Grip;
    let response = ui.add_enabled(
        enabled,
        egui::Button::new("")
            .min_size(Vec2::new(
                if drag {
                    18.0
                } else if cut {
                    38.0
                } else {
                    30.0
                },
                if cut { 30.0 } else { 26.0 },
            ))
            .selected(selected)
            .frame(!drag)
            .sense(if drag {
                Sense::click_and_drag()
            } else {
                Sense::click()
            }),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
    let center = response.rect.center();
    let p = |x, y| center + Vec2::new(x, y);
    let pen = ui.painter();
    let mut color = ui.style().interact(&response).fg_stroke.color;
    if !enabled {
        color = ui.visuals().weak_text_color();
    }
    let stroke = Stroke::new(1.6, color);
    let line = |a, b| {
        pen.line_segment([a, b], stroke);
    };
    let triangle = |a, b, c| {
        pen.add(egui::Shape::convex_polygon(
            vec![a, b, c],
            color,
            Stroke::NONE,
        ));
    };
    match icon {
        Icon::Previous | Icon::Next => {
            let d = if icon == Icon::Next { 1.0 } else { -1.0 };
            line(p(5.5 * d, -6.0), p(5.5 * d, 6.0));
            triangle(p(-5.0 * d, -6.0), p(-5.0 * d, 6.0), p(3.0 * d, 0.0));
        }
        Icon::Play => triangle(p(-4.0, -6.5), p(-4.0, 6.5), p(6.5, 0.0)),
        Icon::Pause => {
            for x in [-3.0, 3.0] {
                pen.rect_filled(
                    egui::Rect::from_center_size(p(x, 0.0), Vec2::new(3.0, 12.0)),
                    0.7,
                    color,
                );
            }
        }
        Icon::Start | Icon::End => {
            scissors(pen, p(-3.5, 1.0), stroke);
            if icon == Icon::Start {
                line(p(4.5, -6.0), p(7.0, -3.5));
                line(p(7.0, -3.5), p(11.5, -9.0));
            } else {
                line(p(5.5, -9.0), p(11.0, -3.5));
                line(p(5.5, -3.5), p(11.0, -9.0));
            }
        }
        Icon::Grip => {
            for y in [-5.0, 0.0, 5.0] {
                for x in [-2.4, 2.4] {
                    pen.circle_filled(p(x, y), 1.25, color);
                }
            }
        }
        Icon::Trash => {
            line(p(-6.5, -4.0), p(6.5, -4.0));
            line(p(-2.5, -6.5), p(2.5, -6.5));
            pen.add(egui::Shape::line(
                vec![p(-5.0, -2.5), p(-4.2, 6.0), p(4.2, 6.0), p(5.0, -2.5)],
                stroke,
            ));
            for x in [-1.5, 1.5] {
                line(p(x, -1.5), p(x, 3.5));
            }
        }
        // An arrow running back to the clip's start edge.
        Icon::Jump => {
            line(p(-6.5, -6.0), p(-6.5, 6.0));
            line(p(-3.0, 0.0), p(6.5, 0.0));
            pen.add(egui::Shape::line(
                vec![p(1.2, -4.2), p(-3.0, 0.0), p(1.2, 4.2)],
                stroke,
            ));
        }
        Icon::Sun => {
            pen.circle_stroke(center, 3.3, stroke);
            for i in 0..8 {
                let v = Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
                line(center + v * 5.3, center + v * 7.6);
            }
        }
        Icon::Moon => {
            let mut path = arc(center, 6.7, -1.55, -6.28);
            path.extend(arc(p(6.0, -6.0), 6.05, 1.45, 3.26));
            pen.add(egui::Shape::closed_line(path, stroke));
        }
        Icon::Restart => {
            pen.add(egui::Shape::line(arc(center, 6.0, -2.7, 2.7), stroke));
            line(p(-6.0, -7.0), p(-6.0, -2.0));
            line(p(-6.0, -2.0), p(-1.0, -2.0));
        }
    }
    response.on_hover_text(tip)
}

fn arc(center: Pos2, r: f32, start: f32, end: f32) -> Vec<Pos2> {
    (0..=24)
        .map(|i| center + Vec2::angled(start + (end - start) * i as f32 / 24.0) * r)
        .collect()
}
