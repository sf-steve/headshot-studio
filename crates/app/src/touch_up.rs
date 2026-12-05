//! Touching up the selected photo by hand: Erase and Restore brushes, and Remove piece
//! for a stray island. Edits are kept per photo, in the photo's own pixels (the core's
//! `Edit`), and saved as they're made. This is another `impl Studio` block, kept apart
//! from main.rs so the painting code is in one place.

use std::path::Path;

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Response, Vec2};
use headshot_core::{
    Color, Edit, Mask, Piece, Reduced, Stroke, TouchUpStore, apply_edits, remove_piece,
};

use crate::worker::Request;
use crate::{Item, ItemState, Studio, Zoom};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Erase,
    Restore,
    RemovePiece,
}

/// A background to judge the cut-out against while touching up: stray dark hair is easy
/// to miss on navy and plain on white.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckOn {
    /// The preset's own background, as it will export.
    Preset,
    White,
    Black,
    Green,
}

impl CheckOn {
    fn colour(self) -> Option<Color> {
        match self {
            Self::Preset => None,
            Self::White => Some(Color([255, 255, 255])),
            Self::Black => Some(Color([0, 0, 0])),
            Self::Green => Some(Color([0, 177, 64])),
        }
    }
}

/// How the preview is drawn in touch-up mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// Show what the mask leaves out as a faint ghost, rather than the finished picture.
    pub ghost: bool,
    pub check_on: CheckOn,
}

impl View {
    /// The background to draw on instead of the preset's, if any.
    pub fn backdrop(self) -> Option<Color> {
        self.check_on.colour()
    }
}

/// The brush settings, kept between photos.
pub struct Brush {
    pub tool: Tool,
    /// Across, in points on screen, so it feels the same at any zoom.
    pub size: f32,
    /// 0 is a hard edge, 1 fades from the centre.
    pub softness: f32,
    /// Show what's been removed. Choosing Restore turns it on and the other tools turn it
    /// off; holding Option switches it for a moment.
    pub show_removed: bool,
    pub check_on: CheckOn,
}

impl Default for Brush {
    fn default() -> Self {
        Self {
            tool: Tool::Erase,
            size: 30.0,
            softness: 0.3,
            show_removed: false,
            check_on: CheckOn::Preset,
        }
    }
}

/// Touch-up mode, while it's on.
#[derive(Default)]
pub struct TouchUp {
    /// The stroke being painted, not yet one of the photo's edits.
    pub stroke: Option<Edit>,
    /// The photo's edits changed, so the person is measured again at the end.
    pub changed: bool,
    pub message: Option<String>,
}

/// A photo's touch-ups and their undo history.
#[derive(Default)]
pub struct TouchUps {
    pub edits: Vec<Edit>,
    /// Earlier lists of edits, for Undo, and the ones undone, for Redo.
    history: Vec<Vec<Edit>>,
    future: Vec<Vec<Edit>>,
    /// The small copies' masks with the edits applied (`None` when there are none).
    edited: Option<Box<Edited>>,
}

struct Edited {
    preview: Mask,
    thumb: Mask,
}

impl TouchUps {
    pub fn new(edits: Vec<Edit>) -> Self {
        Self {
            edits,
            ..Self::default()
        }
    }
}

/// Where touch-ups are kept: a `touchups` folder beside the presets file. The CLI looks in
/// the same place.
pub fn store_beside(presets: Option<&Path>) -> Option<TouchUpStore> {
    presets?
        .parent()
        .map(|dir| TouchUpStore::new(dir.join("touchups")))
}

/// `copy`'s mask with `edits` applied.
fn touched(copy: &Reduced, edits: &[Edit]) -> Mask {
    let mut mask = copy.mask.clone();
    apply_edits(&mut mask, edits, copy.factor);
    mask
}

impl Item {
    /// The preview copy's mask, touched up.
    pub fn preview_mask(&self) -> Option<&Mask> {
        match (&self.touch_ups.edited, &self.state) {
            (Some(edited), _) => Some(&edited.preview),
            (None, ItemState::Ready(prepared)) => Some(&prepared.preview.mask),
            _ => None,
        }
    }

    /// The thumbnail copy's mask, touched up.
    pub fn thumb_mask(&self) -> Option<&Mask> {
        match (&self.touch_ups.edited, &self.state) {
            (Some(edited), _) => Some(&edited.thumb),
            (None, ItemState::Ready(prepared)) => Some(&prepared.thumb.mask),
            _ => None,
        }
    }

    /// Works out the touched-up masks again from the start.
    pub fn rebuild_touched_up(&mut self) {
        let edits = &self.touch_ups.edits;
        self.touch_ups.edited = match &self.state {
            ItemState::Ready(prepared) if !edits.is_empty() => Some(Box::new(Edited {
                preview: touched(&prepared.preview, edits),
                thumb: touched(&prepared.thumb, edits),
            })),
            _ => None,
        };
        self.thumb_dirty = true;
    }

    /// Adds one edit, applying just that one to the masks already worked out.
    fn add_edit(&mut self, edit: Edit) {
        let touch_ups = &mut self.touch_ups;
        touch_ups.history.push(touch_ups.edits.clone());
        touch_ups.future.clear();
        match (&mut touch_ups.edited, &self.state) {
            (Some(edited), ItemState::Ready(prepared)) => {
                edit.apply(&mut edited.preview, prepared.preview.factor);
                edit.apply(&mut edited.thumb, prepared.thumb.factor);
                touch_ups.edits.push(edit);
                self.thumb_dirty = true;
            }
            _ => {
                touch_ups.edits.push(edit);
                self.rebuild_touched_up();
            }
        }
    }
}

impl Studio {
    pub(crate) fn start_touch_up(&mut self) {
        if self
            .selected_item()
            .is_some_and(|item| item.prepared().is_some())
        {
            self.touching_up = Some(TouchUp::default());
            self.preview_dirty = true;
        }
    }

    /// Leaves touch-up mode. If anything changed, the person is measured again, so
    /// erasing a blob above the head corrects the framing.
    pub(crate) fn finish_touch_up(&mut self) {
        let Some(touch_up) = self.touching_up.take() else {
            return;
        };
        self.preview_dirty = true;
        if let Some(item) = self.selected_item().filter(|_| touch_up.changed) {
            let request = Request::Measure(item.path.clone(), item.touch_ups.edits.clone());
            let _ = self.worker.send(request);
        }
    }

    /// The full-size copy's mask with the selected photo's touch-ups, if they're needed.
    pub(crate) fn rebuild_detail_mask(&mut self) {
        self.detail_mask = match (&self.detail, self.selected_item()) {
            (Some((path, detail)), Some(item))
                if *path == item.path && !item.touch_ups.edits.is_empty() =>
            {
                Some(touched(detail, &item.touch_ups.edits))
            }
            _ => None,
        };
    }

    fn commit(&mut self, edit: Edit) {
        let Some(index) = self.selected else { return };
        // The full-size mask takes just the new edit; without one, it's worked out below
        // once the edit is in the list.
        let had_mask = self.detail_mask.is_some();
        if let Some(mask) = &mut self.detail_mask {
            edit.apply(mask, 1.0);
        }
        self.items[index].add_edit(edit);
        if !had_mask {
            self.rebuild_detail_mask();
        }
        self.edits_changed(index);
    }

    /// Saves the photo's edits and redraws it.
    fn edits_changed(&mut self, index: usize) {
        let item = &mut self.items[index];
        item.thumb_dirty = true;
        self.preview_dirty = true;
        let saved = match &self.touch_ups {
            Some(store) => store.put(&item.path, &item.touch_ups.edits),
            None => Ok(()),
        };
        if let Some(touch_up) = &mut self.touching_up {
            touch_up.changed = true;
            touch_up.message = saved
                .err()
                .map(|error| format!("The touch-ups couldn't be saved: {error}"));
        }
    }

    /// Puts the selected photo's edits back to `edits`, from Undo, Redo or Clear.
    fn replace_edits(&mut self, change: impl FnOnce(&mut TouchUps) -> bool) {
        let Some(index) = self.selected else { return };
        let item = &mut self.items[index];
        if change(&mut item.touch_ups) {
            item.rebuild_touched_up();
            self.rebuild_detail_mask();
            self.edits_changed(index);
        }
    }

    pub(crate) fn undo(&mut self) {
        self.replace_edits(|t| match t.history.pop() {
            Some(earlier) => {
                t.future.push(std::mem::replace(&mut t.edits, earlier));
                true
            }
            None => false,
        });
    }

    pub(crate) fn redo(&mut self) {
        self.replace_edits(|t| match t.future.pop() {
            Some(later) => {
                t.history.push(std::mem::replace(&mut t.edits, later));
                true
            }
            None => false,
        });
    }

    /// Removes every touch-up from the photo. Undo brings them back.
    pub(crate) fn clear_touch_ups(&mut self) {
        self.replace_edits(|t| {
            if t.edits.is_empty() {
                return false;
            }
            t.history.push(std::mem::take(&mut t.edits));
            t.future.clear();
            true
        });
    }

    /// How the preview should look now, in touch-up mode: the finished picture, or what's
    /// been removed if that's ticked, the other way round while Option is held.
    pub(crate) fn touch_up_view(&self, ctx: &egui::Context) -> Option<View> {
        self.touching_up.as_ref()?;
        let option_held = ctx.input(|i| i.modifiers.alt);
        Some(View {
            ghost: self.brush.show_removed != option_held,
            check_on: self.brush.check_on,
        })
    }

    /// Where a point on screen falls on the full-size photo, in its pixels.
    fn to_photo(&self, pos: Pos2) -> Option<[f32; 2]> {
        let rect = self.preview_rect?;
        let (placement, canvas) = self.preview_map?;
        let x = (pos.x - rect.min.x) / rect.width() * canvas.x;
        let y = (pos.y - rect.min.y) / rect.height() * canvas.y;
        Some([
            (x - placement.offset_x) / placement.scale,
            (y - placement.offset_y) / placement.scale,
        ])
    }

    /// The brush's radius in the full-size photo's pixels.
    fn brush_radius(&self) -> Option<f32> {
        let rect = self.preview_rect?;
        let (placement, canvas) = self.preview_map?;
        Some(self.brush.size / 2.0 * canvas.x / rect.width() / placement.scale)
    }

    /// Adds the point under the pointer to the stroke being painted, starting one if needed.
    fn extend_stroke(&mut self, pos: Pos2) {
        let (Some(point), Some(radius)) = (self.to_photo(pos), self.brush_radius()) else {
            return;
        };
        let Some(touch_up) = &mut self.touching_up else {
            return;
        };
        match &mut touch_up.stroke {
            Some(Edit::Erase(stroke) | Edit::Restore(stroke)) => {
                // A new point each quarter of the brush is smooth enough, and keeps the
                // saved strokes small.
                let last = stroke.points.last().copied().unwrap_or(point);
                let moved = ((point[0] - last[0]).powi(2) + (point[1] - last[1]).powi(2)).sqrt();
                if moved < radius * 0.25 {
                    return;
                }
                stroke.points.push(point);
            }
            _ => {
                let stroke = Stroke {
                    radius,
                    softness: self.brush.softness,
                    points: vec![point],
                };
                touch_up.stroke = Some(match self.brush.tool {
                    Tool::Restore => Edit::Restore(stroke),
                    _ => Edit::Erase(stroke),
                });
                touch_up.message = None;
            }
        }
        self.preview_dirty = true;
        self.moving = true;
    }

    /// Removes the stray piece under `pos`, or says why it can't.
    fn remove_piece_at(&mut self, pos: Pos2) {
        let Some([x, y]) = self.to_photo(pos) else {
            return;
        };
        let found = self.selected_item().and_then(|item| {
            let factor = item.prepared()?.preview.factor;
            let mut mask = item.preview_mask()?.clone();
            Some(remove_piece(&mut mask, (x, y), factor))
        });
        let message = match found {
            Some(Piece::Removed) => {
                self.commit(Edit::RemovePiece { x, y });
                None
            }
            Some(Piece::Person) => Some("That's part of the person. Use Erase for it."),
            Some(Piece::Nothing) | None => Some("There's no separate piece there to remove."),
        };
        if let Some(touch_up) = &mut self.touching_up {
            touch_up.message = message.map(str::to_owned);
        }
    }

    /// Pointer handling on the preview in touch-up mode: painting instead of moving the
    /// photo. Scroll looks around and pinch zooms, whatever the zoom.
    pub(crate) fn touch_up_on_preview(&mut self, ui: &egui::Ui, response: &Response, view: Rect) {
        if response.hovered() {
            let (scroll, pinch, pointer) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
            self.pan += scroll;
            if (pinch - 1.0).abs() > f32::EPSILON {
                let focus = pointer.map_or(Vec2::ZERO, |p| p - view.center());
                let scale = self.scale_of(self.zoom) * pinch;
                self.set_zoom(Zoom::Scale(scale), focus);
            }
        }

        if self.brush.tool == Tool::RemovePiece {
            if response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if response.clicked()
                && let Some(pos) = response.interact_pointer_pos()
            {
                self.remove_piece_at(pos);
            }
            return;
        }

        if let Some(pos) = response.hover_pos() {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            let painter = ui.painter_at(view);
            let radius = self.brush.size / 2.0;
            painter.circle_stroke(pos, radius, (2.5, Color32::from_black_alpha(140)));
            painter.circle_stroke(pos, radius, (1.0, Color32::WHITE));
        }
        let down = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        match response.interact_pointer_pos().filter(|_| down) {
            Some(pos) => self.extend_stroke(pos),
            None => {
                let stroke = self.touching_up.as_mut().and_then(|t| t.stroke.take());
                if let Some(stroke) = stroke {
                    self.commit(stroke);
                }
            }
        }
    }

    /// The controls for touching up, in the left panel.
    pub(crate) fn touch_up_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("Touch up (this photo)");
        let Some(item) = self
            .selected_item()
            .filter(|item| item.prepared().is_some())
        else {
            ui.small("Select a photo to touch it up.");
            return;
        };
        let count = item.touch_ups.edits.len();
        let (can_undo, can_redo) = (
            !item.touch_ups.history.is_empty(),
            !item.touch_ups.future.is_empty(),
        );
        let Some(touch_up) = &self.touching_up else {
            ui.small(match count {
                0 => "Erase stray hair or background by hand, or bring back what the \
                      cut-out missed."
                    .to_owned(),
                1 => "1 touch-up on this photo.".to_owned(),
                n => format!("{n} touch-ups on this photo."),
            });
            if ui.button("Touch up").clicked() {
                self.start_touch_up();
            }
            return;
        };
        let message = touch_up.message.clone();

        ui.horizontal(|ui| {
            for (tool, name) in [
                (Tool::Erase, "Erase"),
                (Tool::Restore, "Restore"),
                (Tool::RemovePiece, "Remove piece"),
            ] {
                if ui.selectable_label(self.brush.tool == tool, name).clicked()
                    && self.brush.tool != tool
                {
                    self.brush.tool = tool;
                    // Restore needs to see what's been removed; the others, the result.
                    self.brush.show_removed = tool == Tool::Restore;
                }
            }
        });
        ui.small(match self.brush.tool {
            Tool::Erase => {
                "Drag over the preview to remove. Hold Option to see what's \
                            been removed."
            }
            Tool::Restore => {
                "Drag over the faint grey to bring it back. Hold Option to \
                              see the result."
            }
            Tool::RemovePiece => "Click a stray piece, such as a blob of background, to remove it.",
        });
        ui.checkbox(&mut self.brush.show_removed, "Show removed parts")
            .on_hover_text("Hold Option to switch for a moment.");
        ui.label("Check the cut-out on")
            .on_hover_text("A contrasting background makes stray hair easy to spot.");
        ui.horizontal(|ui| {
            for (check_on, name) in [
                (CheckOn::Preset, "Preset's"),
                (CheckOn::White, "White"),
                (CheckOn::Black, "Black"),
                (CheckOn::Green, "Green"),
            ] {
                if ui
                    .selectable_label(self.brush.check_on == check_on, name)
                    .clicked()
                {
                    self.brush.check_on = check_on;
                }
            }
        });
        let brush = self.brush.tool != Tool::RemovePiece;
        ui.add_enabled(
            brush,
            egui::Slider::new(&mut self.brush.size, 4.0..=200.0)
                .logarithmic(true)
                .text("Brush size"),
        );
        ui.add_enabled(
            brush,
            egui::Slider::new(&mut self.brush.softness, 0.0..=1.0).text("Softness"),
        );
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_undo, egui::Button::new("Undo"))
                .on_hover_text("Cmd Z")
                .clicked()
            {
                self.undo();
            }
            if ui
                .add_enabled(can_redo, egui::Button::new("Redo"))
                .on_hover_text("Shift Cmd Z")
                .clicked()
            {
                self.redo();
            }
            if ui
                .add_enabled(count > 0, egui::Button::new("Clear touch-ups"))
                .clicked()
            {
                self.clear_touch_ups();
            }
        });
        if let Some(message) = message {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        if ui.button("Done touching up").clicked() {
            self.finish_touch_up();
        }
    }
}
