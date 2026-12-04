//! Headshot Studio's window: add photos, pick a preset, adjust each one, export them all.
//! All image work happens in `headshot-core`; this file is wiring and controls.

mod worker;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, CursorIcon, Rect, Sense, TextureHandle, TextureOptions, pos2, vec2,
};
use headshot_core::{
    Backdrop, Device, Look, MaskCache, Note, Nudge, OutputNames, PHOTO_EXTENSIONS, Preset,
    PresetLibrary, Quality, Reduced, Source, default_model_path, is_photo, photos_in, render,
    scaled_size,
};
use worker::{ExportBatch, ExportJob, Prepared, Reply, Request};

/// Long edge of the rendered preview, in pixels.
const PREVIEW_EDGE: u32 = 800;
/// Long edge of list thumbnails, in pixels (drawn at half that, for sharp Retina display).
const THUMB_EDGE: u32 = 112;
/// How long the model stays loaded with nothing to do. Unloading gives its memory back
/// (about 1 GB for the 1024 models, half that for the 512 one); loading it again takes
/// 2 to 3 seconds.
const UNLOAD_MODEL_AFTER: Duration = Duration::from_secs(60);
/// Thumbnails rendered per frame, so a preset change doesn't stall the window.
const THUMBS_PER_FRAME: usize = 4;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Headshot Studio")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Headshot Studio",
        options,
        Box::new(|cc| {
            let model = default_model_path();
            let masks = MaskCache::default_dir().map(|dir| MaskCache::new(dir, &model));
            Ok(Box::new(Studio::new(
                &cc.egui_ctx,
                model,
                PresetLibrary::default_path(),
                masks,
                UNLOAD_MODEL_AFTER,
            )))
        }),
    )
}

enum ModelState {
    Loading,
    Ready(Device),
    /// Unloaded after a quiet spell to free memory; loads again when needed.
    Resting,
    Failed(String),
}

enum ItemState {
    Waiting,
    Ready(Box<Prepared>),
    Failed(String),
}

/// One photo in the batch, with its own position adjustment.
struct Item {
    path: PathBuf,
    state: ItemState,
    nudge: Nudge,
    /// Notes from the latest thumbnail render, for the list's warning marks.
    notes: Vec<Note>,
    thumb: Option<TextureHandle>,
    thumb_dirty: bool,
}

impl Item {
    fn prepared(&self) -> Option<&Prepared> {
        match &self.state {
            ItemState::Ready(prepared) => Some(prepared),
            _ => None,
        }
    }

    fn exportable(&self) -> bool {
        self.prepared().is_some_and(|p| p.subject.is_some())
    }

    /// Notes worth showing the user (the fallback method is implied by the others).
    fn warnings(&self) -> impl Iterator<Item = &Note> {
        self.notes.iter().filter(|n| **n != Note::FellBack)
    }
}

enum ExportState {
    Idle,
    Running {
        done: usize,
        total: usize,
    },
    Finished {
        message: String,
        failed: Vec<String>,
    },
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
    transparent: bool,

    items: Vec<Item>,
    selected: Option<usize>,

    preview: Option<TextureHandle>,
    preview_dirty: bool,
    /// The selected photo's position changed this frame (a drag, scroll or slider).
    moving: bool,
    /// The preview was drawn without edge cleaning, to keep up while moving.
    preview_is_draft: bool,
    /// Notes for the selected photo, from its preview render.
    notes: Vec<Note>,

    export: ExportState,
}

impl Studio {
    fn new(
        ctx: &egui::Context,
        model_path: PathBuf,
        presets_path: Option<PathBuf>,
        mask_cache: Option<MaskCache>,
        unload_after: Duration,
    ) -> Self {
        let (worker, replies) = worker::spawn(ctx.clone(), model_path, mask_cache, unload_after);
        let mut studio = Self {
            worker,
            replies,
            model: ModelState::Loading,
            presets_path,
            library: None,
            presets_error: None,
            preset: 0,
            backdrop: Err("no preset".into()),
            transparent: false,
            items: Vec::new(),
            selected: None,
            preview: None,
            preview_dirty: false,
            moving: false,
            preview_is_draft: false,
            notes: Vec::new(),
            export: ExportState::Idle,
        };
        studio.reload_presets();
        studio
    }

    // ----- presets -----

    fn reload_presets(&mut self) {
        let loaded = self
            .presets_path
            .clone()
            .ok_or_else(|| "no config folder found for presets".to_string())
            .and_then(|path| PresetLibrary::load_or_seed(&path).map_err(|e| e.to_string()));
        match loaded {
            Ok(library) => {
                // Keep the same preset selected by name if it still exists.
                let previous = self.current_preset().map(|p| p.name.clone());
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

    fn current_preset(&self) -> Option<&Preset> {
        self.library.as_ref()?.presets.get(self.preset)
    }

    fn load_backdrop(&mut self) {
        self.backdrop = match (&self.library, self.current_preset()) {
            (Some(library), Some(preset)) => {
                Backdrop::from_background(&preset.background, library.base_dir())
                    .map_err(|e| e.to_string())
            }
            (Some(_), None) => Err("the presets file has no presets".into()),
            (None, _) => Err("presets didn't load".into()),
        };
        self.look_changed();
    }

    fn active_backdrop(&self) -> Option<Backdrop> {
        if self.transparent {
            Some(Backdrop::Transparent)
        } else {
            self.backdrop.as_ref().ok().cloned()
        }
    }

    /// The preset or background changed: every picture needs redrawing.
    fn look_changed(&mut self) {
        self.preview_dirty = true;
        for item in &mut self.items {
            item.thumb_dirty = true;
        }
    }

    // ----- photos -----

    /// Adds photos, and the photos inside any folders, skipping ones already listed.
    fn add(&mut self, paths: Vec<PathBuf>) {
        let mut photos = Vec::new();
        for path in paths {
            if path.is_dir() {
                photos.extend(photos_in(&path).unwrap_or_default());
            } else if is_photo(&path) {
                photos.push(path);
            }
        }
        for path in photos {
            if self.items.iter().any(|item| item.path == path) {
                continue;
            }
            // The worker only stops when the window closes, so this can't fail while we run.
            let _ = self.worker.send(Request::Prepare(path.clone()));
            self.items.push(Item {
                path,
                state: ItemState::Waiting,
                nudge: Nudge::default(),
                notes: Vec::new(),
                thumb: None,
                thumb_dirty: false,
            });
        }
        if self.selected.is_none() && !self.items.is_empty() {
            self.select(0);
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = Some(index);
        self.preview_dirty = true;
    }

    fn remove_selected(&mut self) {
        let Some(index) = self.selected else { return };
        self.items.remove(index);
        self.selected = if self.items.is_empty() {
            None
        } else {
            Some(index.min(self.items.len() - 1))
        };
        self.preview_dirty = true;
    }

    fn clear(&mut self) {
        self.items.clear();
        self.selected = None;
        self.preview_dirty = true;
    }

    fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected?)
    }

    /// Changes the selected photo's position adjustment.
    fn set_nudge(&mut self, nudge: Nudge) {
        if let Some(item) = self.selected.and_then(|i| self.items.get_mut(i)) {
            item.nudge = nudge;
            item.thumb_dirty = true;
            self.preview_dirty = true;
            self.moving = true;
        }
    }

    fn poll(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::ModelReady(device) => self.model = ModelState::Ready(device),
                Reply::ModelResting => self.model = ModelState::Resting,
                Reply::ModelFailed(error) => self.model = ModelState::Failed(error),
                Reply::Prepared { path, result } => {
                    // The photo may have been removed while it was being prepared.
                    let Some(index) = self.items.iter().position(|item| item.path == path) else {
                        continue;
                    };
                    let item = &mut self.items[index];
                    item.state = match result {
                        Ok(prepared) => ItemState::Ready(prepared),
                        Err(error) => ItemState::Failed(error),
                    };
                    item.thumb_dirty = true;
                    if self.selected == Some(index) {
                        self.preview_dirty = true;
                    }
                }
                Reply::ExportProgress { done, total } => {
                    self.export = ExportState::Running { done, total };
                }
                Reply::ExportFinished { written, failed } => {
                    let message = match written.as_slice() {
                        [] => "Nothing was saved.".to_string(),
                        [one] => format!("Saved {}", file_name(one)),
                        many => format!(
                            "Saved {} PNGs to {}",
                            many.len(),
                            many[0]
                                .parent()
                                .map_or_else(String::new, |d| d.display().to_string())
                        ),
                    };
                    let failed = failed
                        .into_iter()
                        .map(|(path, error)| format!("{}: {error}", file_name(&path)))
                        .collect();
                    self.export = ExportState::Finished { message, failed };
                }
            }
        }
    }

    // ----- drawing pictures -----

    /// Renders a picture of `prepared` at `edge`, with the same framing as export.
    fn draw(
        &self,
        prepared: &Prepared,
        copy: &Reduced,
        nudge: Nudge,
        edge: u32,
        quality: Quality,
    ) -> Option<(ColorImage, Vec<Note>)> {
        let subject = prepared.subject.as_ref()?;
        let preset = self.current_preset()?;
        let backdrop = self.active_backdrop()?;
        let source = Source {
            photo: &copy.photo,
            mask: &copy.mask,
            factor: copy.factor,
            subject,
        };
        let look = Look {
            preset,
            backdrop: &backdrop,
        };
        let (w, h) = scaled_size(preset, edge);
        let rendered = render(source, look, nudge, (w, h), quality);
        let image =
            ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rendered.image.as_raw());
        Some((image, rendered.notes))
    }

    /// Redraws the preview: a draft while the photo is moving, otherwise in full.
    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let quality = if self.moving {
            Quality::Draft
        } else {
            Quality::Final
        };
        self.preview_dirty = false;
        self.preview_is_draft = quality == Quality::Draft;
        let drawn = self.selected_item().and_then(|item| {
            let prepared = item.prepared()?;
            self.draw(
                prepared,
                &prepared.preview,
                item.nudge,
                PREVIEW_EDGE,
                quality,
            )
        });
        match drawn {
            Some((image, notes)) => {
                self.notes = notes;
                match &mut self.preview {
                    Some(texture) => texture.set(image, TextureOptions::LINEAR),
                    None => {
                        self.preview =
                            Some(ctx.load_texture("preview", image, TextureOptions::LINEAR));
                    }
                }
            }
            None => {
                self.notes.clear();
                self.preview = None;
            }
        }
    }

    /// Redraws a few out-of-date thumbnails; returns true if more are waiting.
    fn refresh_thumbs(&mut self, ctx: &egui::Context) -> bool {
        let dirty: Vec<usize> = (0..self.items.len())
            .filter(|&i| self.items[i].thumb_dirty)
            .collect();
        for &index in dirty.iter().take(THUMBS_PER_FRAME) {
            let item = &self.items[index];
            let drawn = item.prepared().and_then(|prepared| {
                self.draw(
                    prepared,
                    &prepared.thumb,
                    item.nudge,
                    THUMB_EDGE,
                    Quality::Final,
                )
            });
            let item = &mut self.items[index];
            item.thumb_dirty = false;
            match drawn {
                Some((image, notes)) => {
                    item.notes = notes;
                    match &mut item.thumb {
                        Some(texture) => texture.set(image, TextureOptions::LINEAR),
                        None => {
                            let name = format!("thumb-{}", item.path.display());
                            item.thumb =
                                Some(ctx.load_texture(name, image, TextureOptions::LINEAR));
                        }
                    }
                }
                None => {
                    item.notes.clear();
                    item.thumb = None;
                }
            }
        }
        dirty.len() > THUMBS_PER_FRAME
    }

    // ----- export -----

    fn can_export(&self) -> bool {
        self.active_backdrop().is_some()
            && self.current_preset().is_some()
            && !matches!(self.export, ExportState::Running { .. })
    }

    /// Saves the selected photo after asking where.
    fn export_selected(&mut self) {
        let (Some(item), Some(preset)) = (self.selected_item(), self.current_preset()) else {
            return;
        };
        let suggested = OutputNames::default().next(&item.path, &preset.name);
        if let Some(target) = rfd::FileDialog::new()
            .set_file_name(suggested)
            .add_filter("PNG image", &["png"])
            .save_file()
        {
            let job = ExportJob {
                photo: item.path.clone(),
                target,
                nudge: item.nudge,
            };
            self.start_export(vec![job]);
        }
    }

    /// Saves every ready photo into a folder after asking which.
    fn export_all(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.export_all_to(&folder);
        }
    }

    fn export_all_to(&mut self, folder: &Path) {
        let Some(preset) = self.current_preset() else {
            return;
        };
        let mut names = OutputNames::default();
        let jobs = self
            .items
            .iter()
            .filter(|item| item.exportable())
            .map(|item| ExportJob {
                photo: item.path.clone(),
                target: folder.join(names.next(&item.path, &preset.name)),
                nudge: item.nudge,
            })
            .collect();
        self.start_export(jobs);
    }

    fn start_export(&mut self, jobs: Vec<ExportJob>) {
        let (Some(preset), Some(backdrop)) =
            (self.current_preset().cloned(), self.active_backdrop())
        else {
            return;
        };
        let total = jobs.len();
        let _ = self.worker.send(Request::Export(Box::new(ExportBatch {
            preset,
            backdrop,
            jobs,
        })));
        self.export = ExportState::Running { done: 0, total };
    }

    // ----- panels -----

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
            ModelState::Ready(device) => {
                ui.small(format!(
                    "Model ready, running on the {}.",
                    device.describe()
                ));
            }
            ModelState::Resting => {
                ui.small("Model unloaded to save memory; it reloads when needed.");
            }
            ModelState::Failed(error) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Model unavailable: {error}"),
                );
            }
        }
        ui.separator();

        self.photos_section(ui);
        ui.separator();
        self.look_section(ui);
        ui.separator();
        self.position_section(ui);
        ui.separator();
        self.export_section(ui);
    }

    fn photos_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("Photos");
        ui.horizontal(|ui| {
            if ui.button("Add photos…").clicked()
                && let Some(paths) = rfd::FileDialog::new()
                    .add_filter("Images", &PHOTO_EXTENSIONS)
                    .pick_files()
            {
                self.add(paths);
            }
            if ui.button("Add folder…").clicked()
                && let Some(folder) = rfd::FileDialog::new().pick_folder()
            {
                self.add(vec![folder]);
            }
        });
        ui.small("Or drop photos or folders onto the window.");
        if !self.items.is_empty() {
            let waiting = self
                .items
                .iter()
                .filter(|i| matches!(i.state, ItemState::Waiting))
                .count();
            let to_check = self
                .items
                .iter()
                .filter(|i| i.warnings().next().is_some())
                .count();
            let mut summary = format!("{} photos", self.items.len());
            if waiting > 0 {
                summary.push_str(&format!(", {waiting} still being prepared"));
            }
            if to_check > 0 {
                summary.push_str(&format!(", {to_check} to check"));
            }
            ui.label(summary);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.selected.is_some(), egui::Button::new("Remove"))
                    .clicked()
                {
                    self.remove_selected();
                }
                if ui.button("Clear all").clicked() {
                    self.clear();
                }
            });
        }
    }

    fn look_section(&mut self, ui: &mut egui::Ui) {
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
            self.look_changed();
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
    }

    fn position_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("Position (this photo)");
        let Some(item) = self.selected_item() else {
            ui.small("Select a photo to adjust it.");
            return;
        };
        ui.small("Drag the preview to move; scroll or pinch to resize.");
        let mut nudge = item.nudge;
        let mut changed = false;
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
        if ui.button("Reset position").clicked() {
            nudge = Nudge::default();
            changed = true;
        }
        if changed {
            self.set_nudge(nudge);
        }

        let warnings: Vec<_> = self
            .notes
            .iter()
            .filter(|n| **n != Note::FellBack)
            .collect();
        if !warnings.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(ui.visuals().warn_fg_color, "Check this one:");
            for note in warnings {
                ui.label(format!("• {}", note.message()));
            }
        }
    }

    fn export_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("Export");
        let ready = self.items.iter().filter(|i| i.exportable()).count();
        let selected_ready = self.selected_item().is_some_and(Item::exportable);
        let can_export = self.can_export();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    can_export && selected_ready,
                    egui::Button::new("Export this photo…"),
                )
                .clicked()
            {
                self.export_selected();
            }
            if ui
                .add_enabled(
                    can_export && ready > 0,
                    egui::Button::new(format!("Export all ({ready})…")),
                )
                .clicked()
            {
                self.export_all();
            }
        });
        match &self.export {
            ExportState::Idle => {}
            ExportState::Running { done, total } => {
                ui.add(
                    egui::ProgressBar::new(*done as f32 / (*total).max(1) as f32)
                        .text(format!("Exporting {done} of {total}…")),
                );
            }
            ExportState::Finished { message, failed } => {
                ui.add(egui::Label::new(message.as_str()).wrap());
                for failure in failed {
                    ui.colored_label(ui.visuals().error_fg_color, failure);
                }
            }
        }
    }

    fn photo_list(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.strong(format!("Photos ({})", self.items.len()));
        ui.add_space(4.0);
        let thumb_size = vec2(THUMB_EDGE as f32 / 2.0, THUMB_EDGE as f32 / 2.0);
        let mut clicked = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (index, item) in self.items.iter().enumerate() {
                let name = file_name(&item.path);
                ui.horizontal(|ui| {
                    match &item.thumb {
                        Some(texture) => {
                            let image = egui::Image::new((texture.id(), thumb_size))
                                .alt_text(format!("Thumbnail of {name}"))
                                .sense(Sense::click());
                            if ui.add(image).clicked() {
                                clicked = Some(index);
                            }
                        }
                        None => {
                            let (rect, _) = ui.allocate_exact_size(thumb_size, Sense::hover());
                            if matches!(item.state, ItemState::Waiting) {
                                ui.put(rect, egui::Spinner::new());
                            }
                        }
                    }
                    ui.vertical(|ui| {
                        if ui
                            .selectable_label(self.selected == Some(index), &name)
                            .clicked()
                        {
                            clicked = Some(index);
                        }
                        let (status, colour) = match &item.state {
                            ItemState::Waiting => ("Finding the person…".to_string(), None),
                            ItemState::Failed(error) => (
                                format!("Failed: {error}"),
                                Some(ui.visuals().error_fg_color),
                            ),
                            ItemState::Ready(prepared) if prepared.subject.is_none() => {
                                ("No person found".into(), Some(ui.visuals().warn_fg_color))
                            }
                            ItemState::Ready(_) if item.warnings().next().is_some() => {
                                ("Check this one".into(), Some(ui.visuals().warn_fg_color))
                            }
                            ItemState::Ready(_) if item.nudge != Nudge::default() => {
                                ("Adjusted".into(), None)
                            }
                            ItemState::Ready(_) => ("Ready".into(), None),
                        };
                        let text = egui::RichText::new(status).small();
                        ui.add(
                            egui::Label::new(match colour {
                                Some(colour) => text.color(colour),
                                None => text.weak(),
                            })
                            .truncate(),
                        );
                    });
                });
            }
        });
        if let Some(index) = clicked {
            self.select(index);
        }
    }

    fn preview_area(&mut self, ui: &mut egui::Ui) {
        let Some(texture) = &self.preview else {
            let message = match self.selected_item().map(|item| &item.state) {
                None => "Add photos, or drop them here.",
                Some(ItemState::Waiting) => "Finding the person…",
                Some(ItemState::Failed(_)) => "This photo couldn't be opened.",
                Some(ItemState::Ready(_)) => "Nothing to show for this photo.",
            };
            ui.centered_and_justified(|ui| ui.label(message));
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
        let Some(mut nudge) = self.selected_item().map(|item| item.nudge) else {
            return;
        };
        let mut changed = false;
        let drag = response.drag_delta();
        if drag != egui::Vec2::ZERO {
            nudge.x += drag.x / rect.width();
            nudge.y += drag.y / rect.height();
            changed = true;
        }
        if response.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = pinch * (scroll * 0.002).exp();
            if (factor - 1.0).abs() > f32::EPSILON {
                nudge.zoom = (nudge.zoom * factor).clamp(0.5, 2.0);
                changed = true;
            }
        }
        if changed {
            self.set_nudge(nudge);
        }
    }

    /// Up and down arrows move through the list when no control has the keyboard.
    fn keyboard(&mut self, ctx: &egui::Context) {
        if self.items.is_empty() || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let (up, down) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
            )
        });
        let current = self.selected.unwrap_or(0);
        if up && current > 0 {
            self.select(current - 1);
        } else if down && current + 1 < self.items.len() {
            self.select(current + 1);
        }
    }
}

impl eframe::App for Studio {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        self.keyboard(&ctx);

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .collect()
        });
        if !dropped.is_empty() {
            self.add(dropped);
        }

        egui::Panel::left("controls")
            .resizable(false)
            .exact_size(300.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui));
            });
        egui::Panel::right("photos")
            .resizable(false)
            .exact_size(250.0)
            .show(ui, |ui| self.photo_list(ui));
        egui::CentralPanel::default().show(ui, |ui| self.preview_area(ui));

        // Once the photo stops moving, replace a draft preview with a full one.
        if self.preview_dirty || (self.preview_is_draft && !self.moving) {
            self.refresh_preview(&ctx);
            ctx.request_repaint();
        }
        self.moving = false;
        if self.refresh_thumbs(&ctx) {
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

#[cfg(test)]
mod tests;
