use crate::state::{
    Clip, Corner, ExportSettings, GIF_MAX_FPS, LoopMode, QualityPreset, SPEEDS, Sheet,
};
use eframe::egui::{self, ComboBox, Ui};

pub(super) fn speed_control(ui: &mut Ui, speed: &mut u32, id: &str) {
    let label = |pct: u32| format!("{}×", pct as f64 / 100.0);
    ComboBox::from_id_salt(id)
        .width(76.0)
        .selected_text(label(*speed))
        .show_ui(ui, |ui| {
            for pct in SPEEDS {
                ui.selectable_value(speed, pct, label(pct));
            }
        })
        .response
        .on_hover_text("Playback speed for the generated GIF");
}

fn target_size(ui: &mut Ui, s: &mut ExportSettings, custom: &mut bool) {
    let label = |mb| {
        if mb == 0 {
            "Unlimited".to_owned()
        } else {
            format!("{mb} MB")
        }
    };
    ComboBox::from_id_salt("target_size")
        .width(110.0)
        .selected_text(if *custom {
            "Custom".to_owned()
        } else {
            label(s.target_kb / 1000)
        })
        .show_ui(ui, |ui| {
            for mb in [0, 1, 2, 5, 10, 15, 20, 25] {
                if ui
                    .selectable_label(!*custom && s.target_kb == mb * 1000, label(mb))
                    .clicked()
                {
                    *custom = false;
                    s.target_kb = mb * 1000;
                }
            }
            if ui.selectable_label(*custom, "Custom").clicked() {
                *custom = true;
                if s.target_kb == 0 {
                    s.target_kb = 5000;
                }
            }
        });
    if *custom {
        let mut mb = s.target_kb as f64 / 1000.0;
        ui.add(
            egui::DragValue::new(&mut mb)
                .range(0.01..=1000.0)
                .speed(0.05)
                .fixed_decimals(2)
                .suffix(" MB"),
        );
        s.target_kb = (mb * 1000.0).round() as u32;
    }
}

fn layout_control(ui: &mut Ui, s: &mut ExportSettings, clips: usize) {
    ui.label("Layout");
    if ui
        .selectable_label(s.sheet.is_none(), "Sequence")
        .on_hover_text("Play the clips one after another")
        .clicked()
    {
        s.sheet = None;
    }
    if ui
        .selectable_label(s.sheet.is_some(), "Contact sheet")
        .on_hover_text("Play every clip at once in a grid. Shorter clips repeat.")
        .clicked()
        && s.sheet.is_none()
    {
        s.sheet = Some(Sheet::for_clips(clips));
    }
    if let Some(sheet) = &mut s.sheet {
        let side = |value| {
            egui::DragValue::new(value)
                .range(1..=Sheet::MAX_SIDE)
                .speed(0.05)
        };
        ui.add(side(&mut sheet.cols).suffix(" cols"));
        ui.label("×");
        ui.add(side(&mut sheet.rows).suffix(" rows"));
    }
}

fn stamp_control(ui: &mut Ui, stamp: &mut Option<Corner>) {
    ui.label("Timestamp");
    ComboBox::from_id_salt("stamp")
        .width(110.0)
        .selected_text(stamp.map_or("Off", Corner::label))
        .show_ui(ui, |ui| {
            ui.selectable_value(stamp, None, "Off");
            for corner in Corner::ALL {
                ui.selectable_value(stamp, Some(corner), corner.label());
            }
        })
        .response
        .on_hover_text("Show the time in the source video on every frame");
}

pub(super) fn configure(
    ui: &mut Ui,
    s: &mut ExportSettings,
    custom: &mut bool,
    clips: &[Clip],
    (sw, sh): (u32, u32),
    source_fps: f64,
) -> bool {
    let mut edit_crop = false;
    let (cw, ch) = s.crop.map_or((sw, sh), |c| (c.w, c.h));
    let max_w = cw * s.sheet.map_or(1, |sheet| sheet.cols);
    ui.columns(2, |columns| {
        let ui = &mut columns[0];
        ui.horizontal(|ui| {
            ui.label("Width");
            let label = |w| {
                if w == 0 {
                    "Original".to_owned()
                } else {
                    format!("{w} px")
                }
            };
            ComboBox::from_id_salt("width")
                .width(98.0)
                .selected_text(label(s.width.min(max_w)))
                .show_ui(ui, |ui| {
                    for w in [0, 240, 320, 480, 640, 720, 960, 1280, 1600, 1920] {
                        if w <= max_w && (w <= 1280 || s.sheet.is_some()) {
                            ui.selectable_value(&mut s.width, w, label(w));
                        }
                    }
                });
            ui.separator();
            edit_crop = ui
                .button(if s.crop.is_some() {
                    "Edit crop"
                } else {
                    "Crop"
                })
                .clicked();
            ui.weak(format!("{cw}×{ch}"));
        });
        ui.horizontal(|ui| {
            ui.label("Speed");
            speed_control(ui, &mut s.speed_pct, "export_speed");
            ui.separator();
            for mode in [LoopMode::Forever, LoopMode::PingPong, LoopMode::Once] {
                ui.selectable_value(&mut s.loop_mode, mode, mode.label());
            }
        });
        ui.horizontal(|ui| {
            ui.label("Quality");
            for quality in [
                QualityPreset::Compact,
                QualityPreset::Balanced,
                QualityPreset::High,
            ] {
                ui.selectable_value(&mut s.quality, quality, quality.label());
            }
        });
        ui.horizontal(|ui| layout_control(ui, s, clips.len()));
        let ui = &mut columns[1];
        ui.horizontal(|ui| {
            ui.label("Frame rate");
            ui.spacing_mut().slider_width = 175.0;
            ui.add(egui::Slider::new(&mut s.fps, 1..=GIF_MAX_FPS).suffix(" fps"))
                .on_hover_text("Click the number to enter 1–50 fps.");
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for fps in [1, 5, 10, 15, 20, 24, 25, 30, 50] {
                ui.selectable_value(&mut s.fps, fps, fps.to_string());
            }
        });
        ui.horizontal(|ui| {
            ui.label("File size limit");
            target_size(ui, s, custom);
        });
        ui.horizontal(|ui| stamp_control(ui, &mut s.stamp));
    });
    let (w, h) = s.resolved_dims(sw, sh);
    let frames = s.frame_count(clips);
    ui.horizontal(|ui| {
        ui.weak(format!(
            "{w}×{h}  ·  {frames} frames  ·  {:.2}s",
            frames as f64 / s.fps as f64
        ));
        if let Some(sheet) = s.sheet {
            let (cells, n) = (sheet.cells(), clips.len());
            if cells < n {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("Only the first {cells} of {n} clips fit. Add rows or columns."),
                );
            } else if cells > n {
                ui.weak(format!("{} empty cells", cells - n));
            }
        }
        if s.target_kb > 0 {
            ui.weak("Width, fps and quality may decrease to fit.");
        }
        if s.fps as f64 > (source_fps * s.speed()).ceil() {
            ui.colored_label(ui.visuals().warn_fg_color, "Frames repeat");
        }
    });
    edit_crop
}
