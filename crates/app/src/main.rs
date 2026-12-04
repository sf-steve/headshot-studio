//! Headshot Studio's window: open a photo, pick a preset, adjust, export.
//! All image work happens in `headshot-core`; this file is wiring and controls.

mod worker;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{
    self, Color32, ColorImage, CursorIcon, Rect, Sense, TextureHandle, TextureOptions, pos2, vec2,
};
use headshot_core::{
    Backdrop, Note, Nudge, PresetLibrary, ScaleBy, compose, default_model_path, frame,
};
use worker::{Opened, Reply, Request};

/// Long edge of the rendered preview, in pixels.
const PREVIEW_EDGE: u32 = 800;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Headshot Studio")
            .with_inner_size([1120.0, 780.0])
            .with_min_inner_size([760.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Headshot Studio",
        options,
        Box::new(|cc| {
            Ok(Box::new(Studio::new(
                &cc.egui_ctx,
                default_model_path(),
                PresetLibrary::default_path(),
            )))
        }),
    )
}

enum ModelState {
    Loading,
    Ready,
    Failed(String),
}

struct Studio {
    worker: Sender<Request>,
    replies: Receiver<Reply>,
    model: ModelState,

    presets_path: Option<PathBuf>,
    library: Option<PresetLibrary>,
    presets_error: Option<String>,
    preset: usize,
    /// The selected preset's background, loaded; an error if its pattern won't load.
    backdrop: Result<Backdrop, String>,

    photo: Option<Opened>,
    /// The photo being opened, if any; replies for other paths are stale.
    opening: Option<PathBuf>,
    open_error: Option<String>,

    nudge: Nudge,
    transparent: bool,

    preview: Option<TextureHandle>,
    preview_dirty: bool,
    notes: Vec<Note>,

    export: Option<Receiver<Result<PathBuf, String>>>,
    export_result: Option<Result<PathBuf, String>>,
}

impl Studio {
    fn new(ctx: &egui::Context, model_path: PathBuf, presets_path: Option<PathBuf>) -> Self {
        let (worker, replies) = worker::spawn(ctx.clone(), model_path);
        let mut studio = Self {
            worker,
            replies,
            model: ModelState::Loading,
            presets_path,
            library: None,
            presets_error: None,
            preset: 0,
            backdrop: Err("no preset".into()),
            photo: None,
            opening: None,
            open_error: None,
            nudge: Nudge::default(),
            transparent: false,
            preview: None,
            preview_dirty: false,
            notes: Vec::new(),
            export: None,
            export_result: None,
        };
        studio.reload_presets();
        studio
    }

    fn reload_presets(&mut self) {
        let loaded = self
            .presets_path
            .clone()
            .ok_or_else(|| "no config folder found for presets".to_string())
            .and_then(|path| PresetLibrary::load_or_seed(&path).map_err(|e| e.to_string()));
        match loaded {
            Ok(library) => {
                // Keep the same preset selected by name if it still exists.
                let previous = self.current_preset_name();
                self.preset = previous
                    .and_then(|name| library.presets.iter().position(|p| p.name == name))
                    .unwrap_or(0);
                self.library = Some(library);
                self.presets_error = None;
            }
            Err(error) => {
                self.library = None;
                self.presets_error = Some(error);
            }
        }
        self.load_backdrop();
    }

    fn current_preset_name(&self) -> Option<String> {
        let library = self.library.as_ref()?;
        library.presets.get(self.preset).map(|p| p.name.clone())
    }

    fn load_backdrop(&mut self) {
        self.backdrop = match &self.library {
            Some(library) => match library.presets.get(self.preset) {
                Some(preset) => Backdrop::from_background(&preset.background, library.base_dir())
                    .map_err(|e| e.to_string()),
                None => Err("the presets file has no presets".into()),
            },
            None => Err("presets didn't load".into()),
        };
        self.preview_dirty = true;
    }

    fn open(&mut self, path: PathBuf) {
        self.open_error = None;
        self.export_result = None;
        self.opening = Some(path.clone());
        // The worker only stops when the window closes, so this can't fail while we run.
        let _ = self.worker.send(Request::Open(path));
    }

    fn poll(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::ModelReady => self.model = ModelState::Ready,
                Reply::ModelFailed(error) => self.model = ModelState::Failed(error),
                Reply::Opened(opened) if self.opening.as_ref() == Some(&opened.path) => {
                    self.opening = None;
                    self.nudge = Nudge::default();
                    self.photo = Some(*opened);
                    self.preview_dirty = true;
                }
                Reply::Failed { path, error } if self.opening.as_ref() == Some(&path) => {
                    self.opening = None;
                    self.open_error = Some(error);
                }
                Reply::Opened(_) | Reply::Failed { .. } => {} // superseded by a newer open
            }
        }
        if let Some(rx) = &self.export
            && let Ok(result) = rx.try_recv()
        {
            self.export_result = Some(result);
            self.export = None;
        }
    }

    fn active_backdrop(&self) -> Option<Backdrop> {
        if self.transparent {
            Some(Backdrop::Transparent)
        } else {
            self.backdrop.as_ref().ok().cloned()
        }
    }

    /// Renders the preview from the reduced copy, with the same framing as export.
    fn refresh_preview(&mut self, ctx: &egui::Context) {
        self.preview_dirty = false;
        let (Some(photo), Some(library), Some(backdrop)) =
            (&self.photo, &self.library, self.active_backdrop())
        else {
            self.preview = None;
            return;
        };
        let (Some(subject), Some(preset)) = (&photo.subject, library.presets.get(self.preset))
        else {
            self.preview = None;
            self.notes.clear();
            return;
        };

        let fit = PREVIEW_EDGE as f32 / preset.width.max(preset.height) as f32;
        let (w, h) = (
            ((preset.width as f32 * fit).round() as u32).max(1),
            ((preset.height as f32 * fit).round() as u32).max(1),
        );
        let framing = frame(subject, &preset.framing, w, h, ScaleBy::HeadHeight);
        let nudged = framing.nudged(self.nudge, w, h);
        self.notes = framing.notes_for(subject, nudged, w, h);
        let placement = nudged.for_reduced(photo.reduced.factor);
        let image = compose(
            &photo.reduced.photo,
            &photo.reduced.mask,
            &backdrop,
            placement,
            (w, h),
            preset.circle,
        );

        let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], image.as_raw());
        match &mut self.preview {
            Some(texture) => texture.set(image, TextureOptions::LINEAR),
            None => self.preview = Some(ctx.load_texture("preview", image, TextureOptions::LINEAR)),
        }
    }

    /// Asks where to save, then exports there.
    fn choose_export(&mut self, ctx: &egui::Context) {
        let (Some(photo), Some(name)) = (&self.photo, self.current_preset_name()) else {
            return;
        };
        let suggested = format!("{}-{}.png", stem(&photo.path), slug(&name));
        if let Some(target) = rfd::FileDialog::new()
            .set_file_name(suggested)
            .add_filter("PNG image", &["png"])
            .save_file()
        {
            self.export_to(ctx, target);
        }
    }

    /// Renders at full size on a background thread and saves to `target`.
    fn export_to(&mut self, ctx: &egui::Context, target: PathBuf) {
        let (Some(photo), Some(library), Some(backdrop)) =
            (&self.photo, &self.library, self.active_backdrop())
        else {
            return;
        };
        let (Some(subject), Some(preset)) = (
            photo.subject.clone(),
            library.presets.get(self.preset).cloned(),
        ) else {
            return;
        };

        let (photo_full, mask_full) = (Arc::clone(&photo.photo), Arc::clone(&photo.mask));
        let nudge = self.nudge;
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (w, h) = (preset.width, preset.height);
            let placement =
                frame(&subject, &preset.framing, w, h, ScaleBy::HeadHeight).nudged(nudge, w, h);
            let image = compose(
                &photo_full,
                &mask_full,
                &backdrop,
                placement,
                (w, h),
                preset.circle,
            );
            let result = image
                .save(&target)
                .map(|()| target.clone())
                .map_err(|e| format!("could not write {}: {e}", target.display()));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.export = Some(rx);
        self.export_result = None;
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.heading("Headshot Studio");
        ui.add_space(4.0);
        match &self.model {
            ModelState::Loading => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading the model…");
                });
            }
            ModelState::Ready => {}
            ModelState::Failed(error) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Model unavailable: {error}"),
                );
            }
        }
        ui.separator();

        // Photo
        ui.strong("Photo");
        if ui.button("Open photo…").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Images", &["jpg", "jpeg", "png"])
                .pick_file()
        {
            self.open(path);
        }
        ui.small("Or drop a JPEG or PNG onto the window.");
        if let Some(path) = &self.opening {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Finding the person in {}…", file_name(path)));
            });
        } else if let Some(photo) = &self.photo {
            ui.label(format!(
                "{} ({:.1}s)",
                file_name(&photo.path),
                photo.seconds
            ));
            if photo.subject.is_none() {
                ui.colored_label(ui.visuals().warn_fg_color, "No person found in this photo.");
            }
        }
        if let Some(error) = &self.open_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.separator();

        // Look
        ui.strong("Look");
        let mut selected = self.preset;
        if let Some(library) = &self.library {
            let current = library
                .presets
                .get(selected)
                .map_or("(none)", |p| p.name.as_str());
            egui::ComboBox::from_label("Preset")
                .selected_text(current)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for (i, preset) in library.presets.iter().enumerate() {
                        ui.selectable_value(&mut selected, i, &preset.name);
                    }
                });
            if let Some(preset) = library.presets.get(selected) {
                ui.small(format!(
                    "{} × {}{}",
                    preset.width,
                    preset.height,
                    if preset.circle { ", circle" } else { "" }
                ));
            }
        }
        if selected != self.preset {
            self.preset = selected;
            self.load_backdrop();
        }
        if let Some(error) = &self.presets_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if let Err(error) = &self.backdrop
            && !self.transparent
        {
            ui.colored_label(ui.visuals().error_fg_color, format!("Background: {error}"));
        }
        if ui
            .checkbox(&mut self.transparent, "Transparent background")
            .changed()
        {
            self.preview_dirty = true;
        }
        if ui.small_button("Reload presets").clicked() {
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
        ui.separator();

        // Position
        ui.strong("Position");
        ui.small("Drag the preview to move; scroll or pinch to resize.");
        let mut changed = false;
        changed |= ui
            .add(egui::Slider::new(&mut self.nudge.x, -0.5..=0.5).text("Left / right"))
            .changed();
        changed |= ui
            .add(egui::Slider::new(&mut self.nudge.y, -0.5..=0.5).text("Up / down"))
            .changed();
        changed |= ui
            .add(
                egui::Slider::new(&mut self.nudge.zoom, 0.5..=2.0)
                    .logarithmic(true)
                    .text("Size"),
            )
            .changed();
        if ui.button("Reset position").clicked() {
            self.nudge = Nudge::default();
            changed = true;
        }
        if changed {
            self.preview_dirty = true;
        }

        let notes: Vec<_> = self
            .notes
            .iter()
            .filter(|n| **n != Note::FellBack)
            .collect();
        if !notes.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(ui.visuals().warn_fg_color, "Check this one:");
            for note in notes {
                ui.label(format!("• {}", note.message()));
            }
        }
        ui.separator();

        // Export
        let can_export = self.photo.as_ref().is_some_and(|p| p.subject.is_some())
            && self.active_backdrop().is_some()
            && self.export.is_none();
        if ui
            .add_enabled(can_export, egui::Button::new("Export PNG…"))
            .clicked()
        {
            self.choose_export(&ui.ctx().clone());
        }
        if self.export.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Exporting…");
            });
        }
        match &self.export_result {
            Some(Ok(path)) => {
                ui.label(format!("Saved {}", file_name(path)));
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            None => {}
        }
    }

    fn preview_area(&mut self, ui: &mut egui::Ui) {
        let Some(texture) = &self.preview else {
            ui.centered_and_justified(|ui| {
                ui.label(if self.photo.is_some() {
                    "Nothing to show for this photo."
                } else {
                    "Open a photo, or drop one here."
                });
            });
            return;
        };

        // Fit the preview into the panel, keeping its shape.
        let available = ui.available_size() - vec2(24.0, 24.0);
        let [tw, th] = texture.resolution().map(|v| v as f32);
        let fit = (available.x / tw).min(available.y / th);
        let size = vec2(tw * fit, th * fit);
        let (rect, response) = ui
            .centered_and_justified(|ui| ui.allocate_exact_size(size, Sense::click_and_drag()))
            .inner;

        let painter = ui.painter_at(rect);
        paint_checkerboard(&painter, rect);
        painter.image(
            texture.id(),
            rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        let dragging = response.dragged();
        let response = response.on_hover_cursor(if dragging {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        });
        let drag = response.drag_delta();
        if drag != egui::Vec2::ZERO {
            self.nudge.x += drag.x / rect.width();
            self.nudge.y += drag.y / rect.height();
            self.preview_dirty = true;
        }
        if response.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = pinch * (scroll * 0.002).exp();
            if (factor - 1.0).abs() > f32::EPSILON {
                self.nudge.zoom = (self.nudge.zoom * factor).clamp(0.5, 2.0);
                self.preview_dirty = true;
            }
        }
    }
}

impl eframe::App for Studio {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();

        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_owned()));
        if let Some(path) = dropped {
            self.open(path);
        }

        egui::Panel::left("controls")
            .resizable(false)
            .exact_size(290.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui));
            });
        egui::CentralPanel::default().show(ui, |ui| self.preview_area(ui));

        if self.preview_dirty {
            self.refresh_preview(&ctx);
            ctx.request_repaint();
        }
    }
}

fn paint_checkerboard(painter: &egui::Painter, rect: Rect) {
    const CELL: f32 = 12.0;
    painter.rect_filled(rect, 0.0, Color32::from_gray(205));
    let (cols, rows) = (
        (rect.width() / CELL).ceil() as i32,
        (rect.height() / CELL).ceil() as i32,
    );
    for row in 0..rows {
        for col in (row % 2..cols).step_by(2) {
            let min = rect.min + vec2(col as f32 * CELL, row as f32 * CELL);
            let cell = Rect::from_min_size(min, vec2(CELL, CELL)).intersect(rect);
            painter.rect_filled(cell, 0.0, Color32::from_gray(175));
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map_or_else(|| "headshot".into(), |s| s.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests;

/// "Navy circle" -> "navy-circle", for file names.
fn slug(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}
