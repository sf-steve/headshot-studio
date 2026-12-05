//! Presets: the picker in the top bar, and the "Manage presets" window with the list,
//! Edit, New, Duplicate, Delete and sharing with colleagues. Editing happens in the window,
//! with the preview following behind it. Another `impl Studio` block, like touch_up.rs.

use eframe::egui;
use headshot_core::{Background, Color, PHOTO_EXTENSIONS, PatternFit};

use crate::{Studio, colour_field, file_name, labelled, lighter};

impl Studio {
    /// "Preset [Navy v] 1000 x 1000", for the top bar. Fixed while a preset is being
    /// edited, as Save or Cancel has to come first.
    pub(crate) fn preset_picker(&mut self, ui: &mut egui::Ui) {
        let mut selected = self.preset;
        let Some(library) = &self.library else {
            return;
        };
        let current = library
            .presets
            .get(selected)
            .map_or("(none)", |p| p.name.as_str());
        let label = ui.label("Preset");
        ui.add_enabled_ui(self.editor.is_none(), |ui| {
            egui::ComboBox::from_id_salt("preset")
                .selected_text(current)
                .width(170.0)
                .show_ui(ui, |ui| {
                    for (i, preset) in library.presets.iter().enumerate() {
                        ui.selectable_value(&mut selected, i, &preset.name);
                    }
                })
                .response
                .labelled_by(label.id);
        });
        if let Some(preset) = library.presets.get(selected) {
            ui.weak(format!(
                "{} x {}{}",
                preset.width,
                preset.height,
                if preset.circle { ", circle" } else { "" }
            ));
        }
        self.choose_preset(selected);
    }

    fn choose_preset(&mut self, index: usize) {
        if index != self.preset {
            self.preset = index;
            self.confirm_delete = false;
            self.load_backdrop();
        }
    }

    /// The "Manage presets" window. While a preset is being edited it shows the editor,
    /// and it can't be closed until the edit is saved or cancelled.
    pub(crate) fn presets_window(&mut self, ctx: &egui::Context) {
        if !self.presets_open {
            return;
        }
        let mut open = true;
        let mut close = false;
        let editing = self.editor.is_some();
        let mut window = egui::Window::new("Presets")
            .collapsible(false)
            .resizable(false)
            .default_width(300.0)
            .default_pos(egui::pos2(12.0, 44.0));
        if !editing {
            window = window.open(&mut open);
        }
        window.show(ctx, |ui| {
            if self.editor.is_some() {
                self.editor_section(ui);
            } else {
                self.preset_list(ui);
                ui.separator();
                self.sharing(ui);
                ui.add_space(6.0);
                close = ui.button("Close").clicked();
            }
        });
        if !open || close {
            self.presets_open = false;
            self.confirm_delete = false;
        }
    }

    /// Every preset, with Edit, New, Duplicate and Delete for the one picked.
    fn preset_list(&mut self, ui: &mut egui::Ui) {
        let names: Vec<String> = self
            .library
            .as_ref()
            .map(|l| l.presets.iter().map(|p| p.name.clone()).collect())
            .unwrap_or_default();
        ui.small("The one picked here is the one on screen and in the top bar.");
        let mut selected = self.preset;
        for (i, name) in names.iter().enumerate() {
            ui.selectable_value(&mut selected, i, name);
        }
        self.choose_preset(selected);
        ui.add_space(4.0);

        let has_preset = self.current_preset().is_some();
        let can_delete = self.library.as_ref().is_some_and(|l| l.presets.len() > 1);
        if self.confirm_delete {
            let name = self.current_preset().map_or("", |p| p.name.as_str());
            ui.label(format!("Delete \"{name}\" for good?"));
            ui.horizontal(|ui| {
                if ui.button("Delete it").clicked() {
                    self.delete_preset();
                }
                if ui.button("Keep it").clicked() {
                    self.confirm_delete = false;
                }
            });
        } else {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(has_preset, egui::Button::new("Edit"))
                    .clicked()
                {
                    self.edit_preset();
                }
                if ui
                    .add_enabled(self.library.is_some(), egui::Button::new("New"))
                    .clicked()
                {
                    self.new_preset();
                }
                if ui
                    .add_enabled(has_preset, egui::Button::new("Duplicate"))
                    .clicked()
                {
                    self.duplicate_preset();
                }
                if ui
                    .add_enabled(can_delete, egui::Button::new("Delete"))
                    .on_disabled_hover_text("The last preset can't be deleted.")
                    .clicked()
                {
                    self.confirm_delete = true;
                }
            });
        }
        if let Some(error) = &self.presets_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    /// Share, Import and Reload, with any question or news from the last of them.
    fn sharing(&mut self, ui: &mut egui::Ui) {
        ui.strong("Share with colleagues");
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.library.is_some(), egui::Button::new("Share presets…"))
                .on_hover_text("Save every preset, with its images, in one file for colleagues.")
                .clicked()
                && let Some(target) = rfd::FileDialog::new()
                    .set_file_name("headshot-presets.zip")
                    .add_filter("Shared presets", &["zip"])
                    .save_file()
            {
                self.share_presets_to(&target);
            }
            if ui
                .add_enabled(self.library.is_some(), egui::Button::new("Import presets…"))
                .on_hover_text("Add presets a colleague shared.")
                .clicked()
                && let Some(source) = rfd::FileDialog::new()
                    .add_filter("Shared presets", &["zip"])
                    .pick_file()
            {
                self.import_presets_from(&source);
            }
        });
        if ui
            .small_button("Reload presets")
            .on_hover_text("Read the presets file again, after changing it by hand.")
            .clicked()
        {
            self.reload_presets();
        }
        if let Some(library) = &self.library {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(library.path.display().to_string())
                        .small()
                        .weak(),
                )
                .wrap(),
            );
        }
        if let Some((_, replaced)) = &self.pending_import {
            ui.label(format!(
                "Importing replaces your {}: {}.",
                if replaced.len() == 1 {
                    "preset"
                } else {
                    "presets"
                },
                replaced.join(", ")
            ));
            ui.horizontal(|ui| {
                if ui.button("Replace them").clicked() {
                    self.confirm_import();
                }
                if ui.button("Don't import").clicked() {
                    self.pending_import = None;
                }
            });
        }
        match &self.presets_notice {
            Some(Ok(news)) => {
                ui.add(egui::Label::new(news.as_str()).wrap());
            }
            Some(Err(problem)) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
            }
            None => {}
        }
    }

    fn editor_section(&mut self, ui: &mut egui::Ui) {
        let Some(current) = self.current_preset() else {
            self.editor = None;
            return;
        };
        let mut preset = current.clone();
        let is_new = self.editor.as_ref().is_some_and(|e| e.original.is_none());
        ui.strong(if is_new { "New preset" } else { "Edit preset" });
        ui.small("The preview shows your changes as you make them.");
        ui.add_space(4.0);

        labelled(ui, "Name", |ui| {
            ui.add(egui::TextEdit::singleline(&mut preset.name).desired_width(180.0))
        });
        labelled(ui, "Width", |ui| {
            ui.add(
                egui::DragValue::new(&mut preset.width)
                    .range(64..=8000)
                    .suffix(" px"),
            )
        });
        labelled(ui, "Height", |ui| {
            ui.add(
                egui::DragValue::new(&mut preset.height)
                    .range(64..=8000)
                    .suffix(" px"),
            )
        });
        ui.horizontal(|ui| {
            ui.radio_value(&mut preset.circle, false, "Rectangle");
            ui.radio_value(&mut preset.circle, true, "Circle");
        });

        ui.add_space(6.0);
        ui.strong("Background");
        let mut pick_image = false;
        self.background_fields(ui, &mut preset.background, &mut pick_image);

        ui.add_space(6.0);
        ui.strong("Framing");
        let percent = |value: f64, _| format!("{:.0}%", value * 100.0);
        ui.add(
            egui::Slider::new(&mut preset.framing.top_margin, 0.0..=0.4)
                .custom_formatter(percent)
                .text("Space above head"),
        );
        ui.add(
            egui::Slider::new(&mut preset.framing.head_size, 0.15..=0.6)
                .custom_formatter(percent)
                .text("Head size"),
        );
        ui.small("Both as a share of the picture's height. Head size runs from the top of the head to the neck.");

        if Some(&preset) != self.current_preset() {
            self.update_preset(preset);
        }
        if pick_image
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Images", &PHOTO_EXTENSIONS)
                .pick_file()
        {
            self.set_background_image(&path);
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Save").clicked() {
                self.save_preset();
            }
            if ui.button("Cancel").clicked() {
                self.cancel_preset();
            }
        });
        if let Some(error) = self.editor.as_ref().and_then(|e| e.error.as_ref()) {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if let Err(error) = &self.backdrop {
            ui.colored_label(ui.visuals().error_fg_color, format!("Background: {error}"));
        }
    }

    /// The fields for one background. Choosing "Image" without an image yet asks for one
    /// (through `pick_image`, as the file dialog has to wait until the fields are drawn).
    fn background_fields(
        &mut self,
        ui: &mut egui::Ui,
        background: &mut Background,
        pick_image: &mut bool,
    ) {
        #[derive(PartialEq, Clone, Copy)]
        enum Kind {
            Colour,
            Gradient,
            Image,
        }
        let kind = match background {
            Background::Solid { .. } => Kind::Colour,
            Background::Gradient { .. } => Kind::Gradient,
            Background::Pattern { .. } => Kind::Image,
        };
        let mut chosen = kind;
        ui.horizontal(|ui| {
            ui.radio_value(&mut chosen, Kind::Colour, "Colour");
            ui.radio_value(&mut chosen, Kind::Gradient, "Gradient");
            ui.radio_value(&mut chosen, Kind::Image, "Image");
        });
        if chosen != kind {
            if let (Background::Pattern { .. }, Some(editor)) = (&background, &mut self.editor) {
                editor.last_image = Some(background.clone());
            }
            // Carry the colour across, so switching back and forth loses little.
            let colour = match background {
                Background::Solid { color } => *color,
                Background::Gradient { from, .. } => *from,
                Background::Pattern { .. } => Color([0x33, 0x3a, 0x44]),
            };
            match chosen {
                Kind::Colour => *background = Background::Solid { color: colour },
                Kind::Gradient => {
                    *background = Background::Gradient {
                        from: colour,
                        to: lighter(colour),
                        angle: 180.0,
                    }
                }
                Kind::Image => match self.editor.as_ref().and_then(|e| e.last_image.clone()) {
                    Some(image) => *background = image,
                    None => *pick_image = true,
                },
            }
        }

        match background {
            Background::Solid { color } => {
                colour_field(ui, "Colour", color);
            }
            Background::Gradient { from, to, angle } => {
                colour_field(ui, "From", from);
                colour_field(ui, "To", to);
                ui.add(
                    egui::Slider::new(angle, 0.0..=360.0)
                        .step_by(5.0)
                        .text("Angle (degrees)"),
                );
                ui.small("180 runs top to bottom, 90 left to right.");
            }
            Background::Pattern { image, fit } => {
                ui.horizontal(|ui| {
                    ui.label(file_name(image));
                    if ui.button("Choose another…").clicked() {
                        *pick_image = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.radio_value(fit, PatternFit::Cover, "Fill the picture");
                    ui.radio_value(fit, PatternFit::Tile, "Repeat");
                });
            }
        }
    }
}
