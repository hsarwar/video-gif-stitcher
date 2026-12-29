//! Selecting several clips, deleting them, and undoing that.

use super::StitcherApp;
use crate::state::{Clip, PreviewMode, edit_time, total_clip_duration};
use eframe::egui;
use std::time::{Duration, Instant};

const MAX_UNDO: usize = 50;

/// One delete. `added` holds the clips that replaced the deleted ones.
pub(super) struct Undo {
    removed: Vec<(usize, Clip)>,
    added: Vec<u64>,
}

fn count(n: usize) -> String {
    format!("{n} clip{}", if n == 1 { "" } else { "s" })
}

/// The keys held during this frame's click. Reading them from the click itself
/// matters: a quick Ctrl+click can release Ctrl before the frame is drawn.
pub(super) fn click_modifiers(ui: &egui::Ui) -> egui::Modifiers {
    ui.input(|i| {
        i.events
            .iter()
            .rev()
            .find_map(|event| match event {
                egui::Event::PointerButton {
                    button: egui::PointerButton::Primary,
                    modifiers,
                    ..
                } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or(i.modifiers)
    })
}

impl StitcherApp {
    /// Ctrl toggles a clip and Shift selects up to it. A plain click jumps.
    pub(super) fn click_clip(&mut self, id: u64, modifiers: egui::Modifiers) {
        if modifiers.shift {
            let find = |id| self.clips.iter().position(|c| Some(c.id) == id);
            if let Some(to) = find(Some(id)) {
                let from = find(self.select_anchor)
                    .or_else(|| find(self.selected_clip_id))
                    .unwrap_or(to);
                let range = &self.clips[from.min(to)..=from.max(to)];
                self.selection.extend(range.iter().map(|c| c.id));
            }
        } else if modifiers.command {
            if !self.selection.remove(&id) {
                self.selection.insert(id);
            }
            self.select_anchor = Some(id);
        } else {
            self.selection.clear();
            self.select_anchor = Some(id);
            self.jump_to_clip(id);
        }
    }

    pub(super) fn delete_selected(&mut self) {
        if self.selection.is_empty() {
            if !self.clips.is_empty() {
                self.show_toast("Ctrl+click the clips to delete first");
            }
            return;
        }
        let selection = std::mem::take(&mut self.selection);
        self.delete_clips(|c| selection.contains(&c.id));
    }

    pub(super) fn delete_clips(&mut self, doomed: impl Fn(&Clip) -> bool) {
        let first = self.clips.iter().position(&doomed);
        let removed = self.take_clips(doomed);
        let message = match (first, removed.len()) {
            (Some(i), 1) => format!("Deleted clip {}", i + 1),
            (_, n) => format!("Deleted {}", count(n)),
        };
        self.after_clip_change();
        self.offer_undo(removed, Vec::new(), message);
    }

    /// Remove clips, keeping their positions so an undo can put them back.
    pub(super) fn take_clips(&mut self, doomed: impl Fn(&Clip) -> bool) -> Vec<(usize, Clip)> {
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.clips)
            .into_iter()
            .enumerate()
            .partition(|(_, c)| doomed(c));
        self.clips = kept.into_iter().map(|(_, c)| c).collect();
        for (_, clip) in &removed {
            self.edit_buffers.remove(&clip.id);
            self.selection.remove(&clip.id);
        }
        self.dragging_clip_id = None;
        removed
    }

    pub(super) fn offer_undo(
        &mut self,
        removed: Vec<(usize, Clip)>,
        added: Vec<u64>,
        message: String,
    ) {
        if removed.is_empty() {
            return;
        }
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(Undo { removed, added });
        self.toast = Some((message, Instant::now() + Duration::from_secs(7)));
        self.toast_undo = true;
    }

    pub(super) fn undo_delete(&mut self) {
        let Some(Undo { removed, added }) = self.undo.pop() else {
            self.show_toast("Nothing to undo");
            return;
        };
        self.take_clips(|c| added.contains(&c.id));
        self.selected_clip_id = removed.first().map(|(_, c)| c.id);
        let message = format!("Restored {}", count(removed.len()));
        for (index, clip) in removed {
            self.edit_buffers
                .insert(clip.id, (edit_time(clip.start), edit_time(clip.end)));
            self.clips.insert(index.min(self.clips.len()), clip);
        }
        self.after_clip_change();
        self.show_toast(message);
    }

    fn after_clip_change(&mut self) {
        if !self
            .clips
            .iter()
            .any(|c| Some(c.id) == self.selected_clip_id)
        {
            self.selected_clip_id = self.clips.first().map(|c| c.id);
        }
        if self.gif_time > total_clip_duration(&self.clips) {
            self.gif_time = 0.0;
        }
        if self.clips.is_empty() && self.mode == PreviewMode::Gif {
            self.pause_for_edit();
        }
        self.sync_gif_settings_to_engine();
    }
}
