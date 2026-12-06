//! Undo and redo of a photo's position, its edge and colour settings and "Sharpen face",
//! outside touch-up mode (touching up keeps its own history). A drag, a slider drag or a burst of
//! scrolling is one step: a step ends once the mouse is up and nothing has changed for a
//! moment.

use std::time::Duration;

use eframe::egui;
use headshot_core::{Adjust, Nudge};

use crate::{Item, Studio};

/// Seconds without a change, with the mouse up, that end a step.
const QUIET: f64 = 0.3;
/// Steps kept for each photo.
const MAX_STEPS: usize = 200;

/// Where a photo sits, how it's adjusted, and whether its face is sharpened: what undo
/// puts back.
type Placing = (Nudge, Adjust, bool);

#[derive(Default)]
pub struct Steps {
    past: Vec<Placing>,
    future: Vec<Placing>,
    /// How the photo was before the step in progress, if one is.
    before: Option<Placing>,
}

impl Item {
    fn placing(&self) -> Placing {
        (self.nudge, self.adjust, self.sharpen)
    }

    /// Call before changing the position or adjustments.
    pub(crate) fn begin_step(&mut self) {
        if self.steps.before.is_none() {
            self.steps.before = Some(self.placing());
        }
    }

    fn end_step(&mut self) {
        let Some(before) = self.steps.before.take() else {
            return;
        };
        if before != self.placing() {
            self.steps.past.push(before);
            if self.steps.past.len() > MAX_STEPS {
                self.steps.past.remove(0);
            }
            self.steps.future.clear();
        }
    }

    /// Whether Undo has anything to take back, including a step still under way.
    pub(crate) fn can_undo(&self) -> bool {
        !self.steps.past.is_empty() || self.steps.before.is_some_and(|b| b != self.placing())
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.steps.future.is_empty()
    }

    /// Puts back a placing. True if that turned sharpening on or off, which needs the
    /// photo prepared again.
    fn put_placing(&mut self, (nudge, adjust, sharpen): Placing) -> bool {
        self.nudge = nudge;
        self.adjust = adjust;
        self.unsaved = true;
        self.thumb_dirty = true;
        std::mem::replace(&mut self.sharpen, sharpen) != sharpen
    }
}

impl Studio {
    /// Notes that a photo's position or adjustments changed this frame.
    pub(crate) fn changed_step(&mut self) {
        self.step_changed = true;
    }

    /// At the end of each frame: ends the step in progress once the mouse is up and
    /// nothing has changed for a moment.
    pub(crate) fn end_steps(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if std::mem::take(&mut self.step_changed) {
            self.step_changed_at = now;
        }
        if self.items.iter().all(|item| item.steps.before.is_none()) {
            return;
        }
        let held = ctx.input(|i| i.pointer.any_down());
        if held || now - self.step_changed_at < QUIET {
            ctx.request_repaint_after(Duration::from_secs_f64(QUIET));
            return;
        }
        self.finish_steps();
    }

    fn finish_steps(&mut self) {
        for item in &mut self.items {
            item.end_step();
        }
    }

    /// Puts the selected photo back as it was before its last step.
    pub(crate) fn undo_placing(&mut self) {
        self.finish_steps();
        let Some(item) = self.selected.and_then(|i| self.items.get_mut(i)) else {
            return;
        };
        let Some(previous) = item.steps.past.pop() else {
            return;
        };
        item.steps.future.push(item.placing());
        if item.put_placing(previous) {
            self.prepare_selected_again();
        }
        self.preview_dirty = true;
    }

    /// Does again what the last undo took back.
    pub(crate) fn redo_placing(&mut self) {
        self.finish_steps();
        let Some(item) = self.selected.and_then(|i| self.items.get_mut(i)) else {
            return;
        };
        let Some(next) = item.steps.future.pop() else {
            return;
        };
        item.steps.past.push(item.placing());
        if item.put_placing(next) {
            self.prepare_selected_again();
        }
        self.preview_dirty = true;
    }
}
