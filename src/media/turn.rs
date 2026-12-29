//! Phones store sideways frames with a note on how to turn them upright.

use ffmpeg::ffi;
use ffmpeg::util::frame::video::Video as VideoFrame;
use ffmpeg_the_third as ffmpeg;

use crate::state::Crop;

/// Clockwise quarter turns, 0 to 3, that bring a decoded frame upright.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Turn(u8);

impl Turn {
    pub fn of(stream: &ffmpeg::Stream) -> Self {
        // SAFETY: the stream outlives these reads, and FFmpeg gives the size of
        // the side data, which holds nine native integers.
        let counterclockwise = unsafe {
            let codec = (*stream.as_ptr()).codecpar;
            let data = ffi::av_packet_side_data_get(
                (*codec).coded_side_data,
                (*codec).nb_coded_side_data,
                ffi::AVPacketSideDataType::DISPLAYMATRIX,
            );
            if data.is_null() || (*data).size < size_of::<[i32; 9]>() {
                return Self(0);
            }
            let matrix = (*data).data.cast::<[i32; 9]>().read_unaligned();
            ffi::av_display_rotation_get(matrix.as_ptr())
        };
        if !counterclockwise.is_finite() {
            return Self(0);
        }
        Self((-counterclockwise / 90.0).round().rem_euclid(4.0) as u8)
    }

    /// Swaps width and height for a quarter turn, in either direction.
    pub fn size(self, (w, h): (u32, u32)) -> (u32, u32) {
        if self.0 % 2 == 1 { (h, w) } else { (w, h) }
    }

    /// Where an area of the upright picture lies in the decoded frame.
    pub fn source_area(self, c: Crop, (width, height): (u32, u32)) -> Crop {
        let right = width - c.x - c.w;
        let below = height - c.y - c.h;
        let (x, y) = match self.0 {
            0 => (c.x, c.y),
            1 => (c.y, right),
            2 => (right, below),
            _ => (below, c.x),
        };
        let (w, h) = self.size((c.w, c.h));
        Crop { x, y, w, h }
    }

    pub fn upright(self, frame: VideoFrame) -> VideoFrame {
        if self.0 == 0 {
            return frame;
        }
        let (w, h) = (frame.width() as usize, frame.height() as usize);
        let (out_w, out_h) = self.size((frame.width(), frame.height()));
        let mut out = VideoFrame::new(ffmpeg::format::Pixel::RGBA, out_w, out_h);
        let (from, to) = (frame.stride(0), out.stride(0));
        let source = frame.data(0);
        for (y, row) in out
            .data_mut(0)
            .chunks_mut(to)
            .take(out_h as usize)
            .enumerate()
        {
            for (x, pixel) in row.chunks_exact_mut(4).take(out_w as usize).enumerate() {
                let (sx, sy) = match self.0 {
                    1 => (y, h - 1 - x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (w - 1 - y, x),
                };
                let at = sy * from + sx * 4;
                pixel.copy_from_slice(&source[at..at + 4]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{decoder, exporter, open_video_stream, video};
    use crate::state::{ClipRange, ExportSettings};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    fn ffmpeg_run(args: &[&str]) {
        let status = std::process::Command::new(video::executable().unwrap())
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .status();
        assert!(status.unwrap().success(), "{args:?}");
    }

    fn difference(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let sum: u64 = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u64).sum();
        sum as f64 / a.len() as f64
    }

    fn picture(path: &Path) -> Vec<u8> {
        let mut pixels = Vec::new();
        decoder::frames_at(&path.to_path_buf(), &[2.0], 4000, |frame| {
            pixels = frame.pixels.to_vec();
            Ok(())
        })
        .unwrap();
        pixels
    }

    fn first_gif_frame(path: &Path, out: PathBuf) -> image::RgbaImage {
        let clip = ClipRange {
            id: 1,
            start_us: 2_000_000,
            end_us: 2_300_000,
        };
        let settings = ExportSettings {
            width: 0,
            crop: Some(Crop {
                x: 20,
                y: 40,
                w: 160,
                h: 100,
            }),
            ..Default::default()
        };
        let go = AtomicBool::new(false);
        exporter::run_export(
            path.into(),
            out.clone(),
            vec![clip],
            settings,
            &go,
            &|_, _| {},
        )
        .unwrap()
        .unwrap();
        image::open(out).unwrap().to_rgba8()
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn every_rotation_matches_ffmpeg() {
        crate::media::init_ffmpeg().unwrap();
        let source = std::env::var("VGS_TEST_VIDEO").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        for (angle, turns) in [("0", 0), ("-90", 1), ("180", 2), ("90", 3)] {
            let (phone, upright) = (text(&file("phone.mp4")), text(&file("upright.mkv")));
            let copy = ["-display_rotation", angle, "-i", &source, "-t", "4"];
            ffmpeg_run(&[&copy[..], &["-c", "copy", &phone]].concat());
            // FFmpeg turns the pixels themselves here, which is the reference.
            ffmpeg_run(&["-i", &phone, "-c:v", "ffv1", &upright]);
            let (phone, upright) = (Path::new(&phone), Path::new(&upright));

            let (ictx, index, _, meta) = open_video_stream(phone).unwrap();
            assert_eq!(Turn::of(&ictx.stream(index).unwrap()), Turn(turns));
            let expected = if turns % 2 == 1 {
                (360, 640)
            } else {
                (640, 360)
            };
            assert_eq!((meta.width, meta.height), expected, "{angle}");
            let off = difference(&picture(phone), &picture(upright));
            assert!(off < 1.0, "frame at {angle}: {off}");

            let ours = first_gif_frame(phone, file("a.gif"));
            let theirs = first_gif_frame(upright, file("b.gif"));
            assert_eq!(ours.dimensions(), (160, 100));
            let off = difference(&ours, &theirs);
            assert!(off < 4.0, "cropped GIF at {angle}: {off}");
        }
    }
}
