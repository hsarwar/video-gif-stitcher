//! Burns the source time into exported frames.

use std::sync::LazyLock;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use ffmpeg::util::frame::video::Video as VideoFrame;
use ffmpeg_the_third as ffmpeg;

use crate::state::{Corner, fmt_time};

static FONT: LazyLock<FontRef<'static>> = LazyLock::new(|| {
    FontRef::try_from_slice(epaint_default_fonts::HACK_REGULAR).expect("bundled Hack font")
});

/// Draws `sec` on a dark plate in one corner of a packed RGBA frame.
/// The font is monospaced, so the plate does not jitter as the time runs.
pub fn draw(frame: &mut VideoFrame, sec: f64, corner: Corner) {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let stride = frame.stride(0);
    draw_rgba(frame.data_mut(0), stride, w, h, &fmt_time(sec), corner);
}

fn draw_rgba(data: &mut [u8], stride: usize, w: usize, h: usize, text: &str, corner: Corner) {
    let font = &*FONT;
    let chars = text.chars().count() as f32;
    // Hack is about half as wide as its line height. Leave room for the plate.
    let fit = w as f32 * 0.9 / (chars * 0.55 + 0.6);
    let px = (w.min(h) as f32 * 0.075).clamp(13.0, 54.0).min(fit);
    if px < 5.0 {
        return;
    }
    let scale = PxScale::from(px);
    let scaled = font.as_scaled(scale);
    let advance = scaled.h_advance(font.glyph_id('0'));
    let pad = (px * 0.22).round();
    let margin = (px * 0.35).round() as usize;
    let box_w = ((advance * chars + pad * 2.0).ceil() as usize).min(w);
    let box_h = ((px + pad).ceil() as usize).min(h);
    let x0 = if corner.is_left() {
        margin.min(w - box_w)
    } else {
        (w - box_w).saturating_sub(margin)
    };
    let y0 = if corner.is_top() {
        margin.min(h - box_h)
    } else {
        (h - box_h).saturating_sub(margin)
    };

    let mut blend = |x: usize, y: usize, value: f32, alpha: f32| {
        let i = y * stride + x * 4;
        for c in &mut data[i..i + 3] {
            *c = (*c as f32 * (1.0 - alpha) + value * alpha).round() as u8;
        }
    };
    for y in y0..y0 + box_h {
        for x in x0..x0 + box_w {
            blend(x, y, 0.0, 0.65);
        }
    }
    let baseline = y0 as f32 + pad / 2.0 + scaled.ascent();
    for (i, ch) in text.chars().enumerate() {
        let at = point(x0 as f32 + pad + advance * i as f32, baseline);
        let Some(outline) =
            font.outline_glyph(font.glyph_id(ch).with_scale_and_position(scale, at))
        else {
            continue;
        };
        let b = outline.px_bounds();
        outline.draw(|gx, gy, coverage| {
            let (x, y) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
            if (0..w as i32).contains(&x) && (0..h as i32).contains(&y) {
                blend(x as usize, y as usize, 255.0, coverage.min(1.0));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_in_the_chosen_corner_at_any_size() {
        for (w, h) in [(2, 2), (40, 30), (213, 120), (1920, 1080), (90, 400)] {
            for corner in Corner::ALL {
                let stride = w * 4 + 12;
                let mut data = vec![100u8; stride * h];
                draw_rgba(&mut data, stride, w, h, "1:02:03.4", corner);
                let mut bright = 0;
                for (i, px) in data.iter().enumerate() {
                    let (x, y) = (i % stride / 4, i / stride);
                    if x >= w {
                        assert_eq!(*px, 100, "wrote into row padding");
                    } else if *px != 100 && h >= 120 {
                        assert_eq!(y < h / 2, corner.is_top());
                        bright += usize::from(*px > 200);
                    }
                }
                assert_eq!(bright > 0, h >= 120, "{w}x{h}");
            }
        }
    }
}
