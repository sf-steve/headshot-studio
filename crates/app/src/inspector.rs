//! The right-hand panel: everything about the selected photo, and nothing else. Its
//! position, edge, colour and touch-ups, with Undo and Redo for them, "Copy to other
//! photos…" to share its settings, and "Export this photo…". Another `impl Studio` block,
//! like touch_up.rs.

use eframe::egui;
use headshot_core::{Adjust, Nudge};

use crate::worker::{Request, Sharpening};
use crate::{Item, ItemState, Studio, Zoom, file_name};

/// What "Copy to other photos" copies. Remembered while the app is open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CopyChoice {
    pub edge: bool,
    pub brightness: bool,
    pub warmth: bool,
    /// Leave a setting alone on a photo that already has its own (anything but zero).
    pub skip_set: bool,
}

impl Default for CopyChoice {
    /// Edge and brightness, as the old "Use for all" buttons did. Warmth differs from
    /// shoot to shoot, so "Even out warmth" is usually the better tool for it.
    fn default() -> Self {
        Self {
            edge: true,
            brightness: true,
            warmth: false,
            skip_set: false,
        }
    }
}

impl CopyChoice {
    /// `to` with the chosen settings taken from `from`.
    pub fn apply(self, from: Adjust, to: Adjust) -> Adjust {
        let take = |chosen: bool, unset: bool| chosen && (unset || !self.skip_set);
        let mut copied = to;
        if take(self.edge, to.tighten == 0.0 && to.soften == 0.0) {
            copied.tighten = from.tighten;
            copied.soften = from.soften;
        }
        if take(self.brightness, to.brightness == 0.0) {
            copied.brightness = from.brightness;
        }
        if take(self.warmth, to.warmth == 0.0) {
            copied.warmth = from.warmth;
        }
        copied
    }

    fn any(self) -> bool {
        self.edge || self.brightness || self.warmth
    }
}

/// A section's title with its Reset button on the right. Returns true if Reset was
/// pressed. The button is greyed out when there's nothing to reset.
fn section_heading(ui: &mut egui::Ui, title: &str, reset: &str, can_reset: bool) -> bool {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.strong(title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled(can_reset, egui::Button::new(reset).small())
                .clicked()
        })
        .inner
    })
    .inner
}

impl Studio {
    /// The panel for the selected photo. Its footer stays in view; the rest scrolls.
    pub(crate) fn inspector(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("this photo footer")
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.inspector_footer(ui));
        egui::ScrollArea::vertical().show(ui, |ui| {
            self.inspector_body(ui);
            // Room below the last control, so it never sits on the scrolling area's edge.
            ui.add_space(16.0);
        });
    }

    fn inspector_body(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        let touching_up = self.touching_up.is_some();
        let (can_undo, can_redo) = self
            .selected_item()
            .map_or((false, false), |item| (item.can_undo(), item.can_redo()));
        ui.horizontal(|ui| {
            ui.strong("This photo");
            // Touching up has its own Undo and Redo, in its controls.
            if touching_up || self.selected.is_none() {
                return;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(can_redo, egui::Button::new("Redo").small())
                    .on_hover_text(
                        "Shift Cmd Z: this photo's position, edge, sharpening and colour",
                    )
                    .clicked()
                {
                    self.redo_placing();
                }
                if ui
                    .add_enabled(can_undo, egui::Button::new("Undo").small())
                    .on_hover_text("Cmd Z: this photo's position, edge, sharpening and colour")
                    .clicked()
                {
                    self.undo_placing();
                }
            });
        });
        let Some(item) = self.selected_item() else {
            ui.small("Select a photo in the list to adjust it.");
            return;
        };
        ui.add(egui::Label::new(file_name(&item.path)).truncate());
        match &item.state {
            ItemState::Waiting => {
                ui.small("Its controls appear once the person has been found.");
                return;
            }
            ItemState::Failed(_) => {
                ui.small("There's nothing to adjust: the photo couldn't be read.");
                return;
            }
            ItemState::Ready(_) => {}
        }

        let warnings: Vec<String> = item
            .warnings()
            .map(|note| note.message().to_string())
            .collect();
        if !warnings.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().warn_fg_color, "Check this one:");
            for message in warnings {
                ui.label(format!("• {message}"));
            }
        }

        if touching_up {
            self.comparing = false;
            self.touch_up_section(ui);
            return;
        }
        self.position_section(ui);
        self.edge_section(ui);
        self.touch_up_section(ui);
        self.face_section(ui);
        self.colour_section(ui);
    }

    /// "Sharpen face", what came of it, and "Hold to see before".
    fn face_section(&mut self, ui: &mut egui::Ui) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let mut sharpen = item.sharpen;
        let done = item.prepared().map(|p| p.sharpening.clone());
        ui.add_space(10.0);
        ui.strong("Face");
        ui.small(
            "Sharpening redraws fine detail (eyes, lashes, teeth) with a face model, for \
             small or soft photos. Check it still looks like them.",
        );
        let toggled = ui
            .add_enabled(
                self.sharpen_model,
                egui::Checkbox::new(&mut sharpen, "Sharpen face"),
            )
            .on_disabled_hover_text("Run scripts/fetch-model.sh sharpen to install it.")
            .changed();
        let mut held = false;
        if !self.sharpen_model {
            ui.small("Needs the face sharpening model, which isn't installed.");
        } else {
            match (sharpen, done) {
                (true, Some(Sharpening::Done)) => {
                    held = ui
                        .button("Hold to see before")
                        .on_hover_text("Shows the photo without sharpening while held.")
                        .is_pointer_button_down_on();
                }
                (true, Some(Sharpening::NotDone(reason))) => {
                    ui.small(reason);
                }
                (true, Some(Sharpening::Off)) => {
                    ui.small("Sharpening…");
                }
                (false, Some(Sharpening::Done | Sharpening::NotDone(_))) => {
                    ui.small("Going back to the photo as it was…");
                }
                _ => {}
            }
        }
        if held != self.comparing {
            self.comparing = held;
            self.preview_dirty = true;
        }
        if toggled {
            self.set_sharpen(sharpen);
        }
    }

    /// Turns sharpening on or off for the selected photo, as one undo step.
    fn set_sharpen(&mut self, sharpen: bool) {
        let Some(item) = self.selected.and_then(|index| self.items.get_mut(index)) else {
            return;
        };
        item.begin_step();
        item.sharpen = sharpen;
        item.unsaved = true;
        item.thumb_dirty = true;
        self.changed_step();
        self.prepare_selected_again();
    }

    /// After "Sharpen face" changes (ticked, or by undo): the worker prepares the selected
    /// photo again, and its full-size copy is fetched again to match.
    pub(crate) fn prepare_selected_again(&mut self) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let request = Request::Prepare(
            item.path.clone(),
            item.touch_ups.edits.clone(),
            item.sharpen,
        );
        let _ = self.worker.send(request);
        self.detail = None;
        self.detail_mask = None;
        self.detail_requested = None;
        self.comparing = false;
        self.preview_dirty = true;
    }

    /// Pinned at the foot of the panel: what reaches beyond the photo's own settings.
    fn inspector_footer(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let ready = self
            .selected_item()
            .is_some_and(|item| item.prepared().is_some());
        let others = self.items.len().saturating_sub(1);
        if ui
            .add_enabled(
                ready && others > 0 && self.touching_up.is_none(),
                egui::Button::new("Copy to other photos…"),
            )
            .on_hover_text("Give other photos this photo's edge, brightness or warmth.")
            .on_disabled_hover_text("Needs a second photo in the list.")
            .clicked()
        {
            self.copy_open = true;
            self.copy_note = None;
        }
        if let Some(note) = &self.copy_note {
            ui.small(note);
        }
        let exportable = self.selected_item().is_some_and(Item::exportable);
        if ui
            .add_enabled(
                self.can_export() && exportable,
                egui::Button::new("Export this photo…"),
            )
            .on_hover_text("With the export settings on the left.")
            .clicked()
        {
            self.export_selected();
        }
        ui.add_space(8.0);
    }

    fn position_section(&mut self, ui: &mut egui::Ui) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let mut nudge = item.nudge;
        let mut changed = false;
        if section_heading(ui, "Position", "Reset position", nudge != Nudge::default()) {
            nudge = Nudge::default();
            changed = true;
        }
        ui.small(if self.zoom == Zoom::Fit {
            "Drag the preview to move; scroll or pinch to resize."
        } else {
            "Drag the preview to move. Zoomed in, scroll looks around and pinch zooms; \
             resize with Size."
        });
        // Dragging does most of this; the sliders are for exact values.
        egui::CollapsingHeader::new("Exact position")
            .default_open(false)
            .show(ui, |ui| {
                changed |= ui
                    .add(egui::Slider::new(&mut nudge.x, -0.5..=0.5).text("Left / right"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(&mut nudge.y, -0.5..=0.5).text("Up / down"))
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut nudge.zoom, 0.5..=2.0)
                            .logarithmic(true)
                            .text("Size"),
                    )
                    .changed();
            });
        if changed {
            self.set_nudge(nudge);
        }
    }

    fn edge_section(&mut self, ui: &mut egui::Ui) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let mut adjust = item.adjust;
        let edged = adjust.tighten != 0.0 || adjust.soften != 0.0;
        let mut changed = false;
        if section_heading(ui, "Edge", "Reset edge", edged) {
            adjust.tighten = 0.0;
            adjust.soften = 0.0;
            changed = true;
        }
        ui.small("Tighten clears a see-through fringe around hair; soften blurs the edge.");
        changed |= ui
            .add(egui::Slider::new(&mut adjust.tighten, 0.0..=1.0).text("Tighten edge"))
            .changed();
        changed |= ui
            .add(egui::Slider::new(&mut adjust.soften, 0.0..=1.0).text("Soften edge"))
            .changed();
        if changed {
            self.set_adjust(adjust);
        }
    }

    fn colour_section(&mut self, ui: &mut egui::Ui) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let mut adjust = item.adjust;
        let coloured = adjust.brightness != 0.0 || adjust.warmth != 0.0;
        let mut changed = false;
        if section_heading(ui, "Colour", "Reset colour", coloured) {
            adjust.brightness = 0.0;
            adjust.warmth = 0.0;
            changed = true;
        }
        ui.small("Changes the person only, never the background.");
        changed |= ui
            .add(
                egui::Slider::new(&mut adjust.brightness, -1.0..=1.0)
                    .text("Brightness")
                    .suffix(" stops")
                    .fixed_decimals(2),
            )
            .changed();
        changed |= ui
            .add(
                egui::Slider::new(&mut adjust.warmth, -1.0..=1.0)
                    .text("Warmth")
                    .fixed_decimals(2),
            )
            .changed();
        if changed {
            self.set_adjust(adjust);
        }
    }

    /// How many other photos `choice` would change.
    pub(crate) fn copy_targets(&self, choice: CopyChoice) -> usize {
        let (Some(index), Some(from)) = (self.selected, self.selected_item()) else {
            return 0;
        };
        self.items
            .iter()
            .enumerate()
            .filter(|&(i, item)| {
                i != index && choice.apply(from.adjust, item.adjust) != item.adjust
            })
            .count()
    }

    /// Copies the selected photo's chosen settings to the other photos: one undo step for
    /// each photo it changes.
    pub(crate) fn copy_to_others(&mut self) {
        let choice = self.copy_choice;
        let (Some(index), Some(from)) = (self.selected, self.selected_item().map(|i| i.adjust))
        else {
            return;
        };
        let mut changed = 0;
        for (i, item) in self.items.iter_mut().enumerate() {
            let copied = choice.apply(from, item.adjust);
            if i == index || copied == item.adjust {
                continue;
            }
            item.begin_step();
            item.adjust = copied;
            item.unsaved = true;
            item.thumb_dirty = true;
            changed += 1;
        }
        self.changed_step();
        let what: Vec<&str> = [
            (choice.edge, "edge"),
            (choice.brightness, "brightness"),
            (choice.warmth, "warmth"),
        ]
        .into_iter()
        .filter_map(|(chosen, name)| chosen.then_some(name))
        .collect();
        // "edge", "edge and warmth", "edge, brightness and warmth".
        let what = match what.split_last() {
            Some((last, [])) => (*last).to_owned(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => "nothing".to_owned(),
        };
        self.copy_note = Some(match changed {
            0 => "Nothing changed: the other photos already match.".to_owned(),
            1 => format!("Copied {what} to 1 photo."),
            n => format!("Copied {what} to {n} photos."),
        });
    }

    /// The "Copy to other photos" window: what to copy and to which photos.
    pub(crate) fn copy_window(&mut self, ctx: &egui::Context) {
        let Some(from) = self.selected_item().filter(|_| self.copy_open) else {
            self.copy_open = false;
            return;
        };
        let (name, adjust) = (file_name(&from.path), from.adjust);
        let mut choice = self.copy_choice;
        let mut open = true;
        let (mut copy, mut cancel) = (false, false);
        egui::Window::new("Copy to other photos")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(300.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(format!("From {name}:"));
                ui.checkbox(
                    &mut choice.edge,
                    format!(
                        "Edge (tighten {:.2}, soften {:.2})",
                        adjust.tighten, adjust.soften
                    ),
                );
                ui.checkbox(
                    &mut choice.brightness,
                    format!("Brightness ({:+.2} stops)", adjust.brightness),
                );
                ui.checkbox(
                    &mut choice.warmth,
                    format!("Warmth ({:+.2})", adjust.warmth),
                );
                ui.small("Position and touch-ups always stay with their own photo.");
                ui.add_space(4.0);
                ui.checkbox(&mut choice.skip_set, "Skip photos that have their own")
                    .on_hover_text(
                        "A photo keeps any of these it already has; only settings still at \
                         zero are copied to it.",
                    );
                ui.add_space(6.0);
                let targets = self.copy_targets(choice);
                ui.horizontal(|ui| {
                    let text = match targets {
                        0 => "Copy".to_owned(),
                        1 => "Copy to 1 photo".to_owned(),
                        n => format!("Copy to {n} photos"),
                    };
                    copy = ui
                        .add_enabled(targets > 0, egui::Button::new(text))
                        .clicked();
                    cancel = ui.button("Cancel").clicked();
                });
                if targets == 0 {
                    ui.small(if choice.any() {
                        "Nothing would change."
                    } else {
                        "Tick something to copy."
                    });
                }
            });
        self.copy_choice = choice;
        if copy {
            self.copy_to_others();
        }
        self.copy_open = open && !copy && !cancel;
    }
}
