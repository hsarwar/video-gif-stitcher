mod media;
mod state;
mod ui;

use eframe::egui::ViewportBuilder;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("video-gif-stitcher")
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "video-gif-stitcher",
        options,
        Box::new(|cc| Ok(Box::new(ui::StitcherApp::new(cc)))),
    )
}
