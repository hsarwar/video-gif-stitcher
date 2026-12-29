//! Timeline thumbnails for whatever part of the video is in view, plus a
//! large preview of the exact frame under the pointer.

use std::collections::BTreeMap;

use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use crate::media::VideoMeta;
use crate::media::thumbs::{Key, Kind, ThumbWorker, key};
use crate::state::fmt_time;

const CACHE_LIMIT: usize = 500;
const PREVIEW_MAX: Vec2 = Vec2::new(440.0, 280.0);

const FULL_UV: Rect = Rect {
    min: Pos2::ZERO,
    max: Pos2::new(1.0, 1.0),
};

#[derive(Default)]
pub(super) struct Filmstrip {
    worker: Option<ThumbWorker>,
    cache: BTreeMap<Key, TextureHandle>,
    requested: Vec<Key>,
    hover: Option<(Key, TextureHandle)>,
    hover_requested: Option<Key>,
}

impl Filmstrip {
    pub fn open(meta: &VideoMeta, ctx: &egui::Context) -> Self {
        let aspect = meta.width as f32 / meta.height.max(1) as f32;
        Self {
            worker: Some(ThumbWorker::new(
                meta.path.clone(),
                (120.0 * aspect).clamp(16.0, 320.0) as u32,
                (PREVIEW_MAX.y * 1.5 * aspect).clamp(32.0, PREVIEW_MAX.x * 1.5) as u32,
                super::repaint(ctx),
            )),
            ..Default::default()
        }
    }

    pub fn pump(&mut self, ctx: &egui::Context) {
        let Some(worker) = &self.worker else {
            return;
        };
        for thumb in worker.drain() {
            let image = ColorImage::from_rgba_unmultiplied(thumb.size, &thumb.pixels);
            let texture = ctx.load_texture("timeline_frame", image, TextureOptions::LINEAR);
            match thumb.kind {
                Kind::Strip => {
                    self.cache.insert(thumb.key, texture);
                }
                Kind::Hover => self.hover = Some((thumb.key, texture)),
            }
        }
    }

    fn nearest(&self, k: Key) -> Option<(Key, &TextureHandle)> {
        let before = self.cache.range(..=k).next_back();
        let after = self.cache.range(k..).next();
        before
            .into_iter()
            .chain(after)
            .min_by_key(|(other, _)| other.abs_diff(k))
            .map(|(k, t)| (*k, t))
    }

    /// Cover the track edge to edge. Zooming in adds frames instead of space.
    pub fn paint(&mut self, ui: &egui::Ui, track: Rect, duration: f64, aspect: f32) {
        let tile_w = (track.height() * aspect).max(8.0);
        let view = ui.clip_rect().intersect(track);
        if duration <= 0.0 || !view.is_positive() {
            return;
        }
        let painter = ui.painter().with_clip_rect(view);
        let first = ((view.left() - track.left()) / tile_w).floor().max(0.0) as u64;
        let last = ((view.right() - track.left()) / tile_w).ceil() as u64;
        let span = duration * tile_w as f64 / track.width() as f64;
        // Snap to a grid that only halves as you zoom in, so frames already
        // decoded at one zoom level are reused at the next.
        let grid = duration / 2f64.powf((duration / span).log2().ceil().max(0.0));

        let mut wanted = Vec::new();
        for i in first..last {
            let tile = Rect::from_min_size(
                Pos2::new(track.left() + i as f32 * tile_w, track.top()),
                Vec2::new(tile_w, track.height()),
            );
            let center = ((i as f64 + 0.5) * span).min(duration);
            let k = key((center / grid).round() * grid);
            wanted.push(k);
            // Until its own frame arrives, show the closest one dimmed.
            if let Some((found, texture)) = self.nearest(k) {
                let tint = if found == k { 225 } else { 90 };
                painter.image(texture.id(), tile, FULL_UV, Color32::from_white_alpha(tint));
            }
            painter.line_segment(
                [tile.right_top(), tile.right_bottom()],
                Stroke::new(1.0, Color32::from_black_alpha(120)),
            );
        }
        wanted.dedup();
        if wanted != self.requested {
            if let Some(worker) = &self.worker {
                let missing = wanted
                    .iter()
                    .copied()
                    .filter(|k| !self.cache.contains_key(k))
                    .collect();
                worker.request_strip(missing);
            }
            self.requested = wanted;
        }
        self.evict();
    }

    /// Drop the frames furthest from the visible range first.
    fn evict(&mut self) {
        let (Some(&from), Some(&to)) = (self.requested.first(), self.requested.last()) else {
            return;
        };
        while self.cache.len() > CACHE_LIMIT.max(self.requested.len()) {
            let first = *self.cache.first_key_value().unwrap().0;
            let last = *self.cache.last_key_value().unwrap().0;
            if from.saturating_sub(first) >= last.saturating_sub(to) {
                self.cache.pop_first();
            } else {
                self.cache.pop_last();
            }
        }
    }

    /// Enlarged frame above the timeline, following the pointer.
    pub fn show_preview(
        &mut self,
        ctx: &egui::Context,
        pointer_x: f32,
        bottom: f32,
        time: f64,
        meta: &VideoMeta,
    ) {
        let k = key((time * meta.fps).round() / meta.fps);
        if self.hover_requested != Some(k) {
            if let Some(worker) = &self.worker {
                worker.request_hover(k);
            }
            self.hover_requested = Some(k);
        }
        // Use the closest frame available while the exact one is decoding.
        let strip = self.nearest(k);
        let sharp = self.hover.as_ref().map(|(k, t)| (*k, t));
        let texture = sharp
            .into_iter()
            .chain(strip)
            .min_by_key(|(other, _)| other.abs_diff(k))
            .map(|(_, t)| t.id());

        let source = Vec2::new(meta.width.max(1) as f32, meta.height.max(1) as f32);
        let screen = ctx.content_rect();
        let room = Vec2::new(
            PREVIEW_MAX.x,
            PREVIEW_MAX.y.min(bottom - screen.top() - 12.0),
        );
        let size = source * (room.x / source.x).min(room.y / source.y).max(0.0);
        let half = size.x / 2.0 + 8.0;
        let x = if screen.width() > half * 2.0 {
            pointer_x.clamp(screen.left() + half, screen.right() - half)
        } else {
            screen.center().x
        };
        egui::Area::new(egui::Id::unique("timeline_preview"))
            .order(egui::Order::Tooltip)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(Pos2::new(x, bottom))
            .interactable(false)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                let p = ui.painter();
                p.rect_filled(rect.expand(3.0), CornerRadius::same(5), Color32::BLACK);
                if let Some(id) = texture {
                    p.image(id, rect, FULL_UV, Color32::WHITE);
                }
                let label = rect.left_bottom() + Vec2::new(6.0, -26.0);
                super::draw_overlay_chip(p, label, &fmt_time(time));
                if texture.is_none() {
                    p.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "Loading frame…",
                        FontId::proportional(13.0),
                        Color32::GRAY,
                    );
                }
            });
    }

    #[cfg(test)]
    pub fn insert(&mut self, sec: f64, texture: TextureHandle) {
        self.cache.insert(key(sec), texture);
    }

    #[cfg(test)]
    pub fn requested(&self) -> &[Key] {
        &self.requested
    }
}
