mod cli;
mod commands;
mod mcp;
mod media;
mod state;
mod ui;

use std::path::PathBuf;
use std::time::Instant;

use eframe::egui::ViewportBuilder;

fn run_selftest(video_path: PathBuf) -> Result<(), String> {
    media::init_ffmpeg()?;

    let t0 = Instant::now();
    let (mut ictx, stream_index, mut decoder, meta) = media::open_video_stream(&video_path)?;
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "OPEN OK in {open_ms:.1} ms | {} | dur={:.2}s start_time={:.3}s {}x{} fps={:.3} tb={}/{}",
        meta.codec_name,
        meta.duration,
        meta.start_time_sec,
        meta.width,
        meta.height,
        meta.fps,
        meta.time_base.numerator(),
        meta.time_base.denominator()
    );

    let targets = [
        0.0,
        10.0_f64.min(meta.duration),
        meta.duration * 0.25,
        meta.duration * 0.50,
        meta.duration * 0.75,
        meta.duration * 0.95,
        (meta.duration - 2.0).max(0.0),
    ];

    let mut frame = ffmpeg_the_third::util::frame::video::Video::empty();
    for target in targets {
        let ts = Instant::now();
        media::seek_backward(&mut ictx, stream_index, &meta, target)?;
        decoder.flush();
        let mut got = false;
        let mut got_pts = 0.0;
        let mut frames_decoded = 0u32;
        let frame_dur = 1.0 / meta.fps.max(1.0);
        let threshold = (target - frame_dur * 0.45).max(0.0);

        for _ in 0..600 {
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    frames_decoded += 1;
                    got = true;
                    got_pts = media::frame_pts_sec(&frame, meta.time_base, meta.start_time_sec);
                    if got_pts >= threshold {
                        break;
                    }
                    continue;
                }
                Err(ref e) if media::is_eagain(e) => {}
                Err(ffmpeg_the_third::Error::Eof) => break,
                Err(e) => return Err(format!("decode error at {target:.1}s: {e}")),
            }
            let mut sent = false;
            for (st, pkt) in ictx.packets().flatten() {
                if st.index() == stream_index {
                    let _ = decoder.send_packet(&pkt);
                    sent = true;
                    break;
                }
            }
            if !sent {
                break;
            }
        }
        let ms = ts.elapsed().as_secs_f64() * 1000.0;
        if !got {
            return Err(format!("no frame decoded at {target:.2}s"));
        }
        println!(
            "  SEEK target={target:7.2}s -> got pts={got_pts:7.2}s (err={:+.2}s, decoded={frames_decoded:3}, {ms:6.1} ms)",
            got_pts - target
        );
    }

    // Test real 2-clip in-process GIF export into temp dir
    let out_gif = std::env::temp_dir().join("vgs_selftest.gif");
    let _ = std::fs::remove_file(&out_gif);
    let clips = vec![
        state::ClipRange {
            id: 1,
            start_us: ((meta.duration * 0.25).min((meta.duration - 2.0).max(0.0)) * 1_000_000.0)
                as i64,
            end_us: (((meta.duration * 0.25) + 1.5).min(meta.duration) * 1_000_000.0) as i64,
        },
        state::ClipRange {
            id: 2,
            start_us: ((meta.duration * 0.60).min((meta.duration - 2.0).max(0.0)) * 1_000_000.0)
                as i64,
            end_us: (((meta.duration * 0.60) + 1.5).min(meta.duration) * 1_000_000.0) as i64,
        },
    ];
    let settings = state::ExportSettings {
        width: 480,
        fps: 10,
        loop_mode: state::LoopMode::Forever,
        quality: state::QualityPreset::Balanced,
        ..Default::default()
    };
    let te = Instant::now();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (bytes, frames, _) = media::exporter::run_export(
        video_path,
        out_gif.clone(),
        clips,
        settings,
        &cancel,
        &|_, _| {},
    )?
    .ok_or("Export cancelled")?;
    println!(
        "EXPORT OK in {:.2}s | {} ({:.2} MB, {frames} frames)",
        te.elapsed().as_secs_f64(),
        out_gif.display(),
        bytes as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

const APP_TITLE: &str = concat!("GIF Stitcher v", env!("CARGO_PKG_VERSION"));

/// Closes the empty terminal that older Windows versions open with the window.
/// One that the program was started from stays.
#[cfg(windows)]
fn close_own_terminal() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut list = [0; 2];
    // SAFETY: the list has room for the given count.
    unsafe {
        if GetConsoleProcessList(list.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
}

fn main() -> eframe::Result {
    // Windows passes a video dropped on the program, or opened with it.
    let video = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if args.get(1).is_some_and(|s| s == "--version") {
        println!("{APP_TITLE}");
        return Ok(());
    }
    if args.len() >= 3 && args[1] == "--selftest" {
        if let Err(e) = run_selftest(PathBuf::from(&args[2])) {
            eprintln!("SELFTEST FAILED: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if args.len() > 1 && video.is_none() {
        std::process::exit(cli::run(&args[1..]));
    }

    #[cfg(windows)]
    close_own_terminal();

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(APP_TITLE)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/splice.png"))
                    .expect("embedded Splice window icon"),
            )
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "video-gif-stitcher",
        options,
        Box::new(|cc| Ok(Box::new(ui::StitcherApp::new(cc, video)))),
    )
}
