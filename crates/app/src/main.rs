//! Headshot Studio's window: add photos, pick a preset, adjust each one, export them all.
//! All image work happens in `headshot-core`; this file is wiring and controls.

// On Windows, a release build is a windowed program; without this a console window
// would open behind it. Debug builds keep the console, for error output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod steps;
mod touch_up;
mod worker;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, CursorIcon, Rect, Sense, TextureHandle, TextureOptions, Vec2, pos2,
    vec2,
};
use headshot_core::{
    Adjust, Backdrop, Background, Color, Device, ExportSettings, Format, FramingTargets, Look,
    Mask, MaskCache, NAME_PARTS, Note, Nudge, PHOTO_EXTENSIONS, PatternFit, PhotoSettings,
    PhotoStore, Placement, PngSize, Preset, PresetLibrary, Quality, Reduced, SharedPresets, Source,
    default_model_path, is_photo, photos_in, plan_outputs, render, render_touch_up, scaled_size,
};
use steps::Steps;
use touch_up::{Brush, TouchUp, TouchUps, View};
use worker::{ExportBatch, ExportJob, ExportOutput, Prepared, Reply, Request};

/// The preview is rendered at the size it's shown, in screen pixels, but no bigger than
/// the preset itself, and never more than this on its long edge.
const MAX_PREVIEW_EDGE: u32 = 4096;
/// Sizes offered as tick boxes in the Export section, by long edge in pixels.
const COMMON_SIZES: [u32; 5] = [2000, 600, 400, 300, 150];
/// Zoom levels for the - and + buttons, in screen pixels per exported pixel.
const ZOOM_STEPS: [f32; 10] = [0.1, 0.25, 0.33, 0.5, 0.67, 1.0, 1.5, 2.0, 4.0, 8.0];
/// Long edge of list thumbnails, in pixels (drawn at half that, for sharp Retina display).
const THUMB_EDGE: u32 = 112;
/// How long the model stays loaded with nothing to do. Unloading gives its memory back
/// (about 1 GB for the 1024 models, half that for the 512 one); loading it again takes
/// 2 to 3 seconds.
const UNLOAD_MODEL_AFTER: Duration = Duration::from_secs(60);
/// Thumbnails rendered per frame, so a preset change doesn't stall the window.
const THUMBS_PER_FRAME: usize = 4;

/// The icon in the Dock or taskbar while the app runs, built into the program (rendered
/// from `assets/icon.svg` by `scripts/make-icons.sh`). The Mac app bundle and the Windows
/// .exe also carry it as files, for Finder and Explorer.
#[cfg(target_os = "macos")]
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-mac.png");
#[cfg(not(target_os = "macos"))]
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-square.png");

/// The window icon, or none if it can't be read (the app still opens, with the system's
/// generic icon).
fn window_icon() -> Option<egui::IconData> {
    match eframe::icon_data::from_png_bytes(ICON_PNG) {
        Ok(icon) => Some(icon),
        Err(err) => {
            eprintln!("could not read the app icon: {err}");
            None
        }
    }
}

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Headshot Studio")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([900.0, 560.0])
        .with_drag_and_drop(true);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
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
                ExportSettings::default_path(),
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

/// How big the preview is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Zoom {
    /// As big as fits the panel.
    Fit,
    /// Screen pixels per exported pixel: 1.0 shows the picture at its real size, so on a
    /// Retina screen a 1000-pixel picture is 500 points across.
    Scale(f32),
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
    /// Its edge (and colour) adjustments.
    adjust: Adjust,
    /// Notes from the latest thumbnail render, for the list's warning marks.
    notes: Vec<Note>,
    thumb: Option<TextureHandle>,
    thumb_dirty: bool,
    touch_ups: TouchUps,
    /// Undo history for its position and adjustments.
    steps: Steps,
    /// Its settings changed since they were last saved.
    unsaved: bool,
}

impl Item {
    /// What's been set for this photo, as it's saved.
    fn settings(&self) -> PhotoSettings {
        PhotoSettings {
            nudge: self.nudge,
            adjust: self.adjust,
            edits: self.touch_ups.edits.clone(),
        }
    }

    /// How a photo with nothing to check shows in the list.
    fn ready_status(&self) -> &'static str {
        let adjusted = self.nudge != Nudge::default() || !self.adjust.is_none();
        let touched_up = !self.touch_ups.edits.is_empty();
        match (adjusted, touched_up) {
            (true, true) => "Adjusted, touched up",
            (false, true) => "Touched up",
            (true, false) => "Adjusted",
            (false, false) => "Ready",
        }
    }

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

/// The preset being edited. Changes go straight into the library, so the preview and
/// thumbnails show them; this holds what's needed to undo them.
struct Editor {
    /// The preset as it was, put back by Cancel. `None` for a new preset, which Cancel
    /// removes again.
    original: Option<Preset>,
    /// The preset selected before a new one was made, to go back to on Cancel.
    previous: usize,
    /// The last image background, so switching to a colour and back keeps the image.
    last_image: Option<Background>,
    error: Option<String>,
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
    editor: Option<Editor>,
    /// "Delete" was pressed and is waiting for confirmation.
    confirm_delete: bool,
    /// Shared presets that would replace some of ours, waiting for the go-ahead, with
    /// the names they'd replace.
    pending_import: Option<(SharedPresets, Vec<String>)>,
    /// How the last share or import went: `Ok` for news, `Err` for a problem.
    presets_notice: Option<Result<String, String>>,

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
    zoom: Zoom,
    /// How far the picture is moved from the middle of the panel, in points (zoomed in).
    pan: Vec2,
    /// Screen pixels per exported pixel when the picture fits the panel (last layout).
    fit_scale: f32,
    /// Where the picture was last drawn, in points.
    preview_rect: Option<Rect>,
    /// The long edge to render the preview at, from the last layout.
    preview_edge: u32,
    /// The selected photo at full size, for a sharp preview once it stops moving.
    detail: Option<(PathBuf, Box<Reduced>)>,
    /// The photo whose full-size copy was asked for last.
    detail_requested: Option<PathBuf>,
    /// The full-size copy's mask with the photo's touch-ups, when it has any.
    detail_mask: Option<Mask>,
    /// Where the full-size photo sits on the preview picture, and that picture's size in
    /// pixels, for finding the photo pixel under the pointer.
    preview_map: Option<(Placement, Vec2)>,

    /// Touch-up mode, while it's on, and the brush it paints with.
    touching_up: Option<TouchUp>,
    brush: Brush,
    /// How the preview was last drawn in touch-up mode (`None` outside it).
    preview_view: Option<View>,
    /// Where what's set for each photo (position, touch-ups) is saved, and the last batch.
    photo_store: Option<PhotoStore>,
    /// Why a photo's settings or the batch list couldn't be saved, if they couldn't.
    photo_save_error: Option<String>,
    /// The photos open last time, offered again while the list is empty.
    last_batch: Vec<PathBuf>,
    /// The list of photos changed and should be remembered.
    batch_unsaved: bool,
    /// What "Even out warmth" did last, shown under it.
    warmth_note: Option<String>,
    /// A photo's position or adjustments changed this frame.
    step_changed: bool,
    /// When they last changed (egui's clock, in seconds).
    step_changed_at: f64,

    export: ExportState,
    /// Where the running or last export was written, for its message.
    export_folder: Option<PathBuf>,
    settings: ExportSettings,
    settings_path: Option<PathBuf>,
    /// The settings changed and should be saved once the mouse is let go.
    settings_dirty: bool,
    settings_error: Option<String>,
    /// A size being typed into "Other size", not yet added.
    sizes_text: String,
    sizes_error: Option<String>,
    /// The export options window is showing.
    options_open: bool,
    /// How tall the Export section was last frame, to leave room for it.
    export_height: f32,
}

impl Studio {
    fn new(
        ctx: &egui::Context,
        model_path: PathBuf,
        presets_path: Option<PathBuf>,
        settings_path: Option<PathBuf>,
        mask_cache: Option<MaskCache>,
        unload_after: Duration,
    ) -> Self {
        let (worker, replies) = worker::spawn(ctx.clone(), model_path, mask_cache, unload_after);
        // Cmd + and Cmd - zoom the preview, not the whole window.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let (settings, settings_error) = match settings_path.as_deref().map(ExportSettings::load) {
            Some(Err(error)) => (
                ExportSettings::default(),
                Some(format!(
                    "The export settings couldn't be read, so the defaults are used: {error}"
                )),
            ),
            Some(Ok(settings)) => (settings, None),
            None => (ExportSettings::default(), None),
        };
        // Beside the presets file, where the CLI looks for them too.
        let photo_store = presets_path
            .as_deref()
            .and_then(Path::parent)
            .map(|dir| PhotoStore::new(dir.join("photos")));
        let last_batch = photo_store
            .as_ref()
            .map(PhotoStore::last_batch)
            .unwrap_or_default();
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
            editor: None,
            confirm_delete: false,
            pending_import: None,
            presets_notice: None,
            items: Vec::new(),
            selected: None,
            preview: None,
            preview_dirty: false,
            moving: false,
            preview_is_draft: false,
            notes: Vec::new(),
            zoom: Zoom::Fit,
            pan: Vec2::ZERO,
            fit_scale: 1.0,
            preview_rect: None,
            preview_edge: 0,
            detail: None,
            detail_requested: None,
            detail_mask: None,
            preview_map: None,
            touching_up: None,
            brush: Brush::default(),
            preview_view: None,
            photo_store,
            photo_save_error: None,
            warmth_note: None,
            step_changed: false,
            step_changed_at: 0.0,
            last_batch,
            batch_unsaved: false,
            export: ExportState::Idle,
            export_folder: None,
            settings,
            settings_path,
            settings_dirty: false,
            settings_error,
            sizes_text: String::new(),
            sizes_error: None,
            options_open: false,
            export_height: 260.0,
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

    // ----- editing presets -----

    /// Opens the editor on the selected preset.
    fn edit_preset(&mut self) {
        if let Some(preset) = self.current_preset().cloned() {
            self.editor = Some(Editor {
                last_image: matches!(preset.background, Background::Pattern { .. })
                    .then(|| preset.background.clone()),
                original: Some(preset),
                previous: self.preset,
                error: None,
            });
        }
    }

    /// Adds `preset` after the selected one and opens the editor on it. It's only kept
    /// if the editor saves it.
    fn add_preset(&mut self, preset: Preset) {
        let previous = self.preset;
        let Some(library) = &mut self.library else {
            return;
        };
        let index = (previous + 1).min(library.presets.len());
        library.presets.insert(index, preset);
        self.preset = index;
        self.editor = Some(Editor {
            original: None,
            previous,
            last_image: None,
            error: None,
        });
        self.load_backdrop();
    }

    fn new_preset(&mut self) {
        let Some(library) = &self.library else {
            return;
        };
        self.add_preset(Preset {
            name: library.unused_name("New preset"),
            width: 1000,
            height: 1000,
            background: Background::Solid {
                color: Color([0x33, 0x3a, 0x44]),
            },
            framing: FramingTargets::default(),
            circle: false,
        });
    }

    fn duplicate_preset(&mut self) {
        let (Some(library), Some(current)) = (&self.library, self.current_preset()) else {
            return;
        };
        let mut copy = current.clone();
        copy.name = library.unused_name(&format!("{} copy", current.name));
        self.add_preset(copy);
    }

    /// Replaces the selected preset with an edited version and redraws what changed.
    fn update_preset(&mut self, preset: Preset) {
        let Some(current) = self
            .library
            .as_mut()
            .and_then(|l| l.presets.get_mut(self.preset))
        else {
            return;
        };
        let background_changed = current.background != preset.background;
        let looks_changed = Preset {
            name: current.name.clone(),
            ..preset.clone()
        } != *current;
        *current = preset;
        if background_changed {
            self.load_backdrop();
        } else if looks_changed {
            self.look_changed();
        }
        if looks_changed {
            // Draw drafts while a slider or colour is being dragged.
            self.moving = true;
        }
    }

    /// Gives the preset being edited an image background, copying the image in beside
    /// the presets file.
    fn set_background_image(&mut self, source: &Path) {
        let (Some(library), Some(current)) = (&self.library, self.current_preset()) else {
            return;
        };
        match library.import_background(source) {
            Ok(image) => {
                let fit = match current.background {
                    Background::Pattern { fit, .. } => fit,
                    _ => PatternFit::Cover,
                };
                let mut preset = current.clone();
                preset.background = Background::Pattern { image, fit };
                if let Some(editor) = &mut self.editor {
                    editor.last_image = Some(preset.background.clone());
                    editor.error = None;
                }
                self.update_preset(preset);
            }
            Err(error) => {
                if let Some(editor) = &mut self.editor {
                    editor.error = Some(format!("That image can't be used: {error}"));
                }
            }
        }
    }

    /// Checks the name and writes the presets file. The editor stays open if either fails.
    fn save_preset(&mut self) {
        let (Some(library), Some(editor)) = (&mut self.library, &mut self.editor) else {
            return;
        };
        let Some(preset) = library.presets.get_mut(self.preset) else {
            return;
        };
        preset.name = preset.name.trim().to_owned();
        if let Some(problem) = library.name_problem(&library.presets[self.preset].name, self.preset)
        {
            editor.error = Some(problem.to_owned());
            return;
        }
        match library.save() {
            Ok(()) => self.editor = None,
            Err(error) => editor.error = Some(format!("Couldn't save the presets: {error}")),
        }
    }

    /// Puts the preset back as it was, or removes a new one.
    fn cancel_preset(&mut self) {
        let (Some(library), Some(editor)) = (&mut self.library, self.editor.take()) else {
            return;
        };
        match editor.original {
            Some(original) => {
                if let Some(preset) = library.presets.get_mut(self.preset) {
                    *preset = original;
                }
            }
            None => {
                if self.preset < library.presets.len() {
                    library.presets.remove(self.preset);
                }
                self.preset = editor.previous.min(library.presets.len().saturating_sub(1));
            }
        }
        self.load_backdrop();
    }

    /// Removes the selected preset and saves. The last preset can't be removed.
    fn delete_preset(&mut self) {
        self.confirm_delete = false;
        let Some(library) = &mut self.library else {
            return;
        };
        if library.presets.len() < 2 || self.preset >= library.presets.len() {
            return;
        }
        library.presets.remove(self.preset);
        self.preset = self.preset.min(library.presets.len() - 1);
        self.presets_error = library
            .save()
            .err()
            .map(|error| format!("Couldn't save the presets: {error}"));
        self.load_backdrop();
    }

    // ----- sharing presets -----

    /// Writes every preset, with its images, into one file for colleagues.
    fn share_presets_to(&mut self, target: &Path) {
        let Some(library) = &self.library else {
            return;
        };
        self.presets_notice = Some(match library.export_shared(target) {
            Ok(()) => Ok(format!(
                "Saved {} presets to {}. Colleagues can add them with Import presets.",
                library.presets.len(),
                file_name(target)
            )),
            Err(error) => Err(format!("Couldn't share the presets: {error}")),
        });
    }

    /// Reads a colleague's presets. If any would replace one of ours, waits for the
    /// go-ahead; otherwise adds them straight away.
    fn import_presets_from(&mut self, source: &Path) {
        let Some(library) = &self.library else {
            return;
        };
        self.pending_import = None;
        match SharedPresets::read(source) {
            Ok(shared) => {
                let replaced = shared.replaces(library);
                if replaced.is_empty() {
                    self.finish_import(shared);
                } else {
                    self.presets_notice = None;
                    self.pending_import = Some((shared, replaced));
                }
            }
            Err(error) => self.presets_notice = Some(Err(format!("Couldn't import: {error}"))),
        }
    }

    fn confirm_import(&mut self) {
        if let Some((shared, _)) = self.pending_import.take() {
            self.finish_import(shared);
        }
    }

    fn finish_import(&mut self, shared: SharedPresets) {
        let Some(library) = &mut self.library else {
            return;
        };
        self.presets_notice = Some(match library.import_shared(shared) {
            Ok(summary) => {
                let total = summary.added.len() + summary.replaced.len();
                Ok(format!(
                    "Imported {total} {} ({} new, {} replaced).",
                    if total == 1 { "preset" } else { "presets" },
                    summary.added.len(),
                    summary.replaced.len()
                ))
            }
            Err(error) => Err(format!("Couldn't import: {error}")),
        });
        // The preset on screen may have been replaced.
        self.load_backdrop();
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
            // What was set for this photo last time, if anything.
            let saved = self
                .photo_store
                .as_ref()
                .map(|store| store.get(&path))
                .unwrap_or_default();
            // The worker only stops when the window closes, so this can't fail while we run.
            let _ = self
                .worker
                .send(Request::Prepare(path.clone(), saved.edits.clone()));
            self.items.push(Item {
                path,
                state: ItemState::Waiting,
                nudge: saved.nudge,
                adjust: saved.adjust,
                notes: Vec::new(),
                thumb: None,
                thumb_dirty: false,
                touch_ups: TouchUps::new(saved.edits),
                steps: Steps::default(),
                unsaved: false,
            });
            self.batch_unsaved = true;
        }
        if self.selected.is_none() && !self.items.is_empty() {
            self.select(0);
        }
    }

    fn select(&mut self, index: usize) {
        if self.selected != Some(index) {
            self.finish_touch_up();
        }
        self.selected = Some(index);
        self.preview_dirty = true;
    }

    fn remove_selected(&mut self) {
        self.finish_touch_up();
        self.save_photos();
        let Some(index) = self.selected else { return };
        self.items.remove(index);
        self.batch_unsaved = true;
        self.selected = if self.items.is_empty() {
            None
        } else {
            Some(index.min(self.items.len() - 1))
        };
        self.preview_dirty = true;
    }

    fn clear(&mut self) {
        self.finish_touch_up();
        self.save_photos();
        // The batch list keeps these photos, so they can be opened again.
        self.items.clear();
        self.selected = None;
        self.preview_dirty = true;
    }

    fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected?)
    }

    /// Saves the settings of photos that changed, and the list of photos. A drag changes
    /// them every frame, so this waits until the mouse is let go.
    fn save_photos(&mut self) {
        let Some(store) = &self.photo_store else {
            return;
        };
        let mut errors = Vec::new();
        for item in self.items.iter_mut().filter(|item| item.unsaved) {
            item.unsaved = false;
            if let Err(error) = store.put(&item.path, &item.settings()) {
                errors.push(format!("{}: {error}", file_name(&item.path)));
            }
        }
        // An empty list is never saved, so "Clear all" can be undone by reopening.
        if std::mem::take(&mut self.batch_unsaved) && !self.items.is_empty() {
            let paths: Vec<PathBuf> = self.items.iter().map(|item| item.path.clone()).collect();
            if let Err(error) = store.set_last_batch(&paths) {
                errors.push(format!("the list of photos: {error}"));
            }
            self.last_batch = paths;
        }
        if !errors.is_empty() {
            self.photo_save_error = Some(format!("Couldn't save {}", errors.join("; ")));
        }
    }

    /// Changes the selected photo's edge and colour adjustments.
    fn set_adjust(&mut self, adjust: Adjust) {
        if let Some(item) = self.selected.and_then(|i| self.items.get_mut(i)) {
            item.begin_step();
            item.adjust = adjust;
            self.step_changed = true;
            item.unsaved = true;
            item.thumb_dirty = true;
            self.preview_dirty = true;
            self.moving = true;
        }
    }

    /// Gives every photo the selected photo's edge settings.
    fn edge_for_all(&mut self) {
        let Some(Adjust {
            tighten, soften, ..
        }) = self.selected_item().map(|item| item.adjust)
        else {
            return;
        };
        self.changed_step();
        for item in &mut self.items {
            item.begin_step();
            item.adjust.tighten = tighten;
            item.adjust.soften = soften;
            item.unsaved = true;
            item.thumb_dirty = true;
        }
        self.preview_dirty = true;
    }

    /// Gives every photo the selected photo's brightness.
    fn brightness_for_all(&mut self) {
        let Some(brightness) = self.selected_item().map(|item| item.adjust.brightness) else {
            return;
        };
        self.changed_step();
        for item in &mut self.items {
            item.begin_step();
            item.adjust.brightness = brightness;
            item.unsaved = true;
            item.thumb_dirty = true;
        }
        self.preview_dirty = true;
    }

    /// Sets each photo's warmth to bring it into line with the rest, from the cast
    /// measured when it was prepared. Photos that couldn't be measured are left alone.
    fn even_out_warmth(&mut self) {
        let casts: Vec<_> = self
            .items
            .iter()
            .map(|item| match &item.state {
                ItemState::Ready(prepared) => prepared.cast,
                _ => None,
            })
            .collect();
        let measured = casts.iter().flatten().count();
        if measured < 2 {
            self.warmth_note = Some(
                "Nothing to even out: fewer than two photos have white or grey to measure \
                 by."
                .to_owned(),
            );
            return;
        }
        let (mut no_neutral, mut loading) = (Vec::new(), 0);
        let settings = headshot_core::even_out_warmth(&casts);
        for (item, setting) in self.items.iter_mut().zip(settings) {
            let Some(warmth) = setting else {
                match item.state {
                    ItemState::Ready(_) => no_neutral.push(file_name(&item.path)),
                    ItemState::Waiting => loading += 1,
                    ItemState::Failed(_) => {} // already marked in the list
                }
                continue;
            };
            if item.adjust.warmth != warmth {
                item.begin_step();
                item.adjust.warmth = warmth;
                item.unsaved = true;
                item.thumb_dirty = true;
            }
        }
        self.preview_dirty = true;
        self.step_changed = true;
        let mut note = format!("Evened out warmth across {measured} photos.");
        if !no_neutral.is_empty() {
            note.push_str(&format!(
                " Left alone, with no white or grey to measure by: {}.",
                no_neutral.join(", ")
            ));
        }
        if loading > 0 {
            note.push_str(&format!(
                " {loading} still loading; press again when they're ready."
            ));
        }
        self.warmth_note = Some(note);
    }

    /// Changes the selected photo's position adjustment.
    fn set_nudge(&mut self, nudge: Nudge) {
        if let Some(item) = self.selected.and_then(|i| self.items.get_mut(i)) {
            item.begin_step();
            item.nudge = nudge;
            self.step_changed = true;
            item.unsaved = true;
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
                    item.rebuild_touched_up();
                    if self.selected == Some(index) {
                        self.preview_dirty = true;
                    }
                }
                Reply::Detail { path, result } => {
                    // Without it the preview carries on from the reduced copy.
                    let selected = self.selected_item().map(|item| &item.path);
                    if let (Ok(copy), Some(true)) = (result, selected.map(|p| *p == path)) {
                        self.detail = Some((path, copy));
                        self.rebuild_detail_mask();
                        self.preview_dirty = true;
                    }
                }
                Reply::Measured { path, result } => {
                    let item = self.items.iter_mut().find(|item| item.path == path);
                    if let (Some(item), Ok(subject)) = (item, result)
                        && let ItemState::Ready(prepared) = &mut item.state
                    {
                        prepared.subject = subject;
                        item.thumb_dirty = true;
                        self.preview_dirty = true;
                    }
                }
                Reply::ExportProgress { done, total } => {
                    self.export = ExportState::Running { done, total };
                }
                Reply::ExportFinished { written, failed } => {
                    let message = match (written.as_slice(), &self.export_folder) {
                        ([], _) => "Nothing was saved.".to_string(),
                        ([one], _) => format!("Saved {}", file_name(one)),
                        // The folder's name, not its whole path, which would fill the panel.
                        (many, Some(folder)) => {
                            format!("Saved {} images to {}", many.len(), file_name(folder))
                        }
                        (many, None) => format!("Saved {} images.", many.len()),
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

    /// Renders a picture of `copy` with `mask` at `edge`, with the same framing as export.
    /// In touch-up mode, `view` can show what the mask leaves out, or check the cut-out on
    /// another background.
    fn draw(
        &self,
        prepared: &Prepared,
        (copy, mask): (&Reduced, &Mask),
        (nudge, adjust): (Nudge, Adjust),
        edge: u32,
        quality: Quality,
        view: Option<View>,
    ) -> Option<(ColorImage, Vec<Note>, Placement)> {
        let subject = prepared.subject.as_ref()?;
        let preset = self.current_preset()?;
        let backdrop = match view.and_then(View::backdrop) {
            Some(colour) => Backdrop::Solid(colour),
            None => self.active_backdrop()?,
        };
        let source = Source {
            photo: &copy.photo,
            mask,
            factor: copy.factor,
            subject,
            adjust,
        };
        let look = Look {
            preset,
            backdrop: &backdrop,
        };
        let (w, h) = scaled_size(preset, edge);
        let rendered = if view.is_some_and(|view| view.ghost) {
            render_touch_up(source, look, nudge, (w, h), quality)
        } else {
            render(source, look, nudge, (w, h), quality)
        };
        let image =
            ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rendered.image.as_raw());
        Some((image, rendered.notes, rendered.placement))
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
        let view = self.touch_up_view(ctx);
        self.preview_view = view;
        let edge = if self.preview_edge == 0 {
            THUMB_EDGE // not laid out yet
        } else {
            self.preview_edge
        };
        let drawn = self.selected_item().and_then(|item| {
            let prepared = item.prepared()?;
            // The full-size photo once it's here and the photo is still; the reduced copy
            // while it moves, since that has to keep up with the mouse.
            let (copy, mask) = match &self.detail {
                Some((path, detail)) if *path == item.path && quality == Quality::Final => {
                    (&**detail, self.detail_mask.as_ref().unwrap_or(&detail.mask))
                }
                _ => (&prepared.preview, item.preview_mask()?),
            };
            // A stroke being painted shows straight away, before it's one of the edits.
            let stroke = self.touching_up.as_ref().and_then(|t| t.stroke.as_ref());
            let painted;
            let mask = match stroke {
                Some(stroke) => {
                    let mut with_stroke = mask.clone();
                    stroke.apply(&mut with_stroke, copy.factor);
                    painted = with_stroke;
                    &painted
                }
                None => mask,
            };
            let photo = (item.nudge, item.adjust);
            self.draw(prepared, (copy, mask), photo, edge, quality, view)
        });
        // Past 100%, show each pixel as a sharp square rather than smoothing it.
        let options = match self.zoom {
            Zoom::Scale(scale) if scale > 1.0 => TextureOptions {
                magnification: egui::TextureFilter::Nearest,
                ..TextureOptions::LINEAR
            },
            _ => TextureOptions::LINEAR,
        };
        match drawn {
            Some((image, notes, placement)) => {
                self.notes = notes;
                let size = vec2(image.width() as f32, image.height() as f32);
                self.preview_map = Some((placement, size));
                match &mut self.preview {
                    Some(texture) => texture.set(image, options),
                    None => {
                        self.preview = Some(ctx.load_texture("preview", image, options));
                    }
                }
            }
            None => {
                self.notes.clear();
                self.preview = None;
                self.preview_map = None;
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
                let mask = item.thumb_mask()?;
                self.draw(
                    prepared,
                    (&prepared.thumb, mask),
                    (item.nudge, item.adjust),
                    THUMB_EDGE,
                    Quality::Final,
                    None,
                )
            });
            let item = &mut self.items[index];
            item.thumb_dirty = false;
            match drawn {
                Some((image, notes, _)) => {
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
            && self.settings.name_problem().is_none()
            && !matches!(self.export, ExportState::Running { .. })
    }

    /// The presets an export uses, without loading their backgrounds: cheap enough for
    /// the summary, which is drawn every frame.
    fn export_presets(&self) -> Vec<&Preset> {
        let Some(current) = self.current_preset() else {
            return Vec::new();
        };
        let mut presets = vec![current];
        if let Some(library) = &self.library {
            for preset in self
                .settings
                .also_presets
                .iter()
                .filter_map(|n| library.find(n))
            {
                if !presets.iter().any(|p| p.name == preset.name) {
                    presets.push(preset);
                }
            }
        }
        presets
    }

    /// The presets an export uses: the one on screen, then any others ticked, each with
    /// its background loaded. An error names the preset whose background won't load.
    fn export_looks(&self) -> Result<Vec<(Preset, Backdrop)>, String> {
        let (Some(library), Some(current), Some(backdrop)) =
            (&self.library, self.current_preset(), self.active_backdrop())
        else {
            return Err("there's no preset to export with".into());
        };
        let mut looks = vec![(current.clone(), backdrop)];
        for name in &self.settings.also_presets {
            let Some(preset) = library.find(name) else {
                continue; // renamed or deleted since it was ticked
            };
            if looks.iter().any(|(p, _)| p.name == preset.name) {
                continue;
            }
            let backdrop = if self.transparent {
                Backdrop::Transparent
            } else {
                Backdrop::from_background(&preset.background, library.base_dir())
                    .map_err(|e| format!("the background of {}: {e}", preset.name))?
            };
            looks.push((preset.clone(), backdrop));
        }
        Ok(looks)
    }

    /// The jobs for `items`, writing into `folder`.
    fn export_jobs(
        &self,
        looks: &[(Preset, Backdrop)],
        items: &[&Item],
        folder: &Path,
    ) -> Vec<ExportJob> {
        let presets: Vec<&Preset> = looks.iter().map(|(p, _)| p).collect();
        let photos: Vec<PathBuf> = items.iter().map(|item| item.path.clone()).collect();
        let plan = plan_outputs(&photos, &presets, &self.settings);
        items
            .iter()
            .zip(plan)
            .map(|(item, outputs)| ExportJob {
                photo: item.path.clone(),
                nudge: item.nudge,
                adjust: item.adjust,
                edits: item.touch_ups.edits.clone(),
                outputs: outputs
                    .into_iter()
                    .map(|output| ExportOutput {
                        look: output.preset,
                        size: output.size,
                        target: folder.join(output.path),
                    })
                    .collect(),
            })
            .collect()
    }

    /// Saves the selected photo: asks for a file name when it makes one file, or for a
    /// folder when it makes several (more presets or sizes).
    fn export_selected(&mut self) {
        let looks = match self.export_looks() {
            Ok(looks) => looks,
            Err(error) => return self.export_failed(error),
        };
        let Some(item) = self.selected_item() else {
            return;
        };
        let Some(job) = self
            .export_jobs(&looks, &[item], Path::new(""))
            .into_iter()
            .next()
        else {
            return;
        };
        if let [only] = job.outputs.as_slice() {
            let format = self.settings.format;
            let Some(target) = rfd::FileDialog::new()
                .set_file_name(only.target.to_string_lossy())
                .add_filter(format.describe(), &[format.extension()])
                .save_file()
            else {
                return;
            };
            let folder = target.parent().map(Path::to_owned);
            let job = ExportJob {
                outputs: vec![ExportOutput {
                    look: only.look,
                    size: only.size,
                    target,
                }],
                ..job
            };
            self.start_export(looks, vec![job], folder);
        } else if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            let jobs = self.export_jobs(&looks, &[item], &folder);
            self.start_export(looks, jobs, Some(folder));
        }
    }

    /// Saves every ready photo into a folder after asking which.
    fn export_all(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.export_all_to(&folder);
        }
    }

    fn export_all_to(&mut self, folder: &Path) {
        let looks = match self.export_looks() {
            Ok(looks) => looks,
            Err(error) => return self.export_failed(error),
        };
        let items: Vec<&Item> = self.items.iter().filter(|item| item.exportable()).collect();
        let jobs = self.export_jobs(&looks, &items, folder);
        self.start_export(looks, jobs, Some(folder.to_owned()));
    }

    fn start_export(
        &mut self,
        looks: Vec<(Preset, Backdrop)>,
        jobs: Vec<ExportJob>,
        folder: Option<PathBuf>,
    ) {
        let total = jobs.len();
        let _ = self.worker.send(Request::Export(Box::new(ExportBatch {
            looks,
            settings: self.settings.clone(),
            jobs,
        })));
        self.export_folder = folder;
        self.export = ExportState::Running { done: 0, total };
    }

    fn export_failed(&mut self, error: String) {
        self.export = ExportState::Finished {
            message: "Nothing was saved.".into(),
            failed: vec![format!("Couldn't load {error}")],
        };
    }

    fn save_settings(&mut self) {
        self.settings_dirty = false;
        if let Some(path) = &self.settings_path {
            self.settings_error = self
                .settings
                .save(path)
                .err()
                .map(|e| format!("The export settings couldn't be saved: {e}"));
        }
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

        if self.editor.is_some() {
            self.editor_section(ui);
            return;
        }
        self.photos_section(ui);
        ui.separator();
        self.look_section(ui);
        ui.separator();
        if self.touching_up.is_none() {
            self.position_section(ui);
            ui.separator();
        }
        self.touch_up_section(ui);
        if self.touching_up.is_none() {
            ui.separator();
            self.edge_section(ui);
            self.colour_section(ui);
        }
        // Room below the last control, so it never sits on the scrolling area's edge.
        ui.add_space(16.0);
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
        if self.items.is_empty() && !self.last_batch.is_empty() {
            let count = self.last_batch.len();
            if ui
                .button(format!("Reopen last photos ({count})"))
                .on_hover_text("The photos from last time, each as you left it.")
                .clicked()
            {
                self.add(self.last_batch.clone());
            }
        }
        if let Some(error) = &self.photo_save_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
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
            self.confirm_delete = false;
            self.load_backdrop();
        }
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
        // Used now and then, so folded away to keep the panel short.
        egui::CollapsingHeader::new("Share and import presets")
            .default_open(false)
            .show(ui, |ui| {
                if ui.small_button("Reload presets").clicked() {
                    self.reload_presets();
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            self.library.is_some(),
                            egui::Button::new("Share presets…").small(),
                        )
                        .on_hover_text(
                            "Save every preset, with its images, in one file for colleagues.",
                        )
                        .clicked()
                        && let Some(target) = rfd::FileDialog::new()
                            .set_file_name("headshot-presets.zip")
                            .add_filter("Shared presets", &["zip"])
                            .save_file()
                    {
                        self.share_presets_to(&target);
                    }
                    if ui
                        .add_enabled(
                            self.library.is_some(),
                            egui::Button::new("Import presets…").small(),
                        )
                        .on_hover_text("Add presets a colleague shared.")
                        .clicked()
                        && let Some(source) = rfd::FileDialog::new()
                            .add_filter("Shared presets", &["zip"])
                            .pick_file()
                    {
                        self.import_presets_from(&source);
                    }
                });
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
            });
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

    fn position_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("Position (this photo)");
        let Some(item) = self.selected_item() else {
            ui.small("Select a photo to adjust it.");
            return;
        };
        ui.small(if self.zoom == Zoom::Fit {
            "Drag the preview to move; scroll or pinch to resize."
        } else {
            "Drag the preview to move. Zoomed in, scroll looks around and pinch zooms; \
             resize with Size."
        });
        let mut nudge = item.nudge;
        let mut changed = false;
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

    /// Folded away until it's wanted, so the panel stays short.
    fn edge_section(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Edge (this photo)")
            .default_open(false)
            .show(ui, |ui| self.edge_controls(ui));
    }

    fn edge_controls(&mut self, ui: &mut egui::Ui) {
        let Some(item) = self.selected_item() else {
            ui.small("Select a photo to adjust its edge.");
            return;
        };
        ui.small("Tighten clears a see-through fringe around hair; soften blurs the edge.");
        let mut adjust = item.adjust;
        let mut changed = false;
        changed |= ui
            .add(egui::Slider::new(&mut adjust.tighten, 0.0..=1.0).text("Tighten edge"))
            .changed();
        changed |= ui
            .add(egui::Slider::new(&mut adjust.soften, 0.0..=1.0).text("Soften edge"))
            .changed();
        if changed {
            self.set_adjust(adjust);
        }
        let several = self.items.len() > 1;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(several, egui::Button::new("Use for all photos"))
                .on_hover_text("Give every photo this photo's edge settings.")
                .clicked()
            {
                self.edge_for_all();
            }
            if ui.button("Reset edge").clicked() {
                self.set_adjust(Adjust {
                    tighten: 0.0,
                    soften: 0.0,
                    ..adjust
                });
            }
        });
    }

    fn colour_section(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Colour (this photo)")
            .default_open(false)
            .show(ui, |ui| self.colour_controls(ui));
    }

    fn colour_controls(&mut self, ui: &mut egui::Ui) {
        let Some(item) = self.selected_item() else {
            ui.small("Select a photo to adjust its colour.");
            return;
        };
        ui.small("Changes the person only, never the background.");
        let mut adjust = item.adjust;
        let mut changed = false;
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
        let several = self.items.len() > 1;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(several, egui::Button::new("Use this brightness for all"))
                .on_hover_text("Give every photo this photo's brightness.")
                .clicked()
            {
                self.brightness_for_all();
            }
            if ui.button("Reset colour").clicked() {
                self.set_adjust(Adjust {
                    brightness: 0.0,
                    warmth: 0.0,
                    ..adjust
                });
            }
        });
        if ui
            .add_enabled(several, egui::Button::new("Even out warmth"))
            .on_hover_text(
                "Measures each photo on the white and grey parts of the person, such as \
                 shirts, never on skin, and brings their warmth into line. Brightness is \
                 left to you.",
            )
            .clicked()
        {
            self.even_out_warmth();
        }
        if let Some(note) = &self.warmth_note {
            ui.small(note);
        }
    }

    fn export_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("Export");
        ui.small(self.export_summary());
        self.sizes_list(ui);
        if ui.button("Export options…").clicked() {
            self.options_open = true;
        }
        if let Some(problem) = self.settings.name_problem() {
            ui.colored_label(ui.visuals().error_fg_color, problem);
        }
        if let Some(error) = &self.settings_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }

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

    /// The export options, in a window of their own so the controls panel stays short.
    fn options_window(&mut self, ctx: &egui::Context) {
        let mut open = self.options_open;
        let mut done = false;
        egui::Window::new("Export options")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(320.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                self.export_options(ui);
                ui.add_space(6.0);
                done = ui.button("Done").clicked();
            });
        self.options_open = open && !done;
    }

    /// The sizes to export, as tick boxes: the preset's own (always), common ones and any
    /// typed in. Each shows its real width and height for the preset on screen.
    fn sizes_list(&mut self, ui: &mut egui::Ui) {
        let Some(preset) = self.current_preset().cloned() else {
            return;
        };
        ui.add_space(2.0);
        ui.label("Sizes");
        let own = preset.width.max(preset.height);
        let size_text = |edge| {
            let (width, height) = scaled_size(&preset, edge);
            format!("{width} x {height}")
        };
        let mut always = true;
        ui.add_enabled(
            false,
            egui::Checkbox::new(
                &mut always,
                format!("{} (the preset's size)", size_text(own)),
            ),
        );

        let mut extra = self.settings.extra_sizes.clone();
        let mut offered: Vec<u32> = COMMON_SIZES
            .iter()
            .chain(&extra)
            .copied()
            .filter(|&edge| edge != own)
            .collect();
        offered.sort_unstable_by(|a, b| b.cmp(a));
        offered.dedup();
        // Side by side, wrapping, so the Export buttons stay in view.
        ui.horizontal_wrapped(|ui| {
            for edge in offered {
                let mut ticked = extra.contains(&edge);
                let hint =
                    format!("{edge} pixels on the long edge. Other presets keep their own shape.");
                if ui
                    .checkbox(&mut ticked, size_text(edge))
                    .on_hover_text(hint)
                    .changed()
                {
                    if ticked {
                        extra.push(edge);
                    } else {
                        extra.retain(|&e| e != edge);
                    }
                }
            }
        });

        ui.horizontal(|ui| {
            let field = labelled(ui, "Other size", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.sizes_text)
                        .hint_text("pixels")
                        .desired_width(60.0),
                )
            });
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Add").clicked() || entered {
                match ExportSettings::parse_sizes(&self.sizes_text) {
                    Ok(sizes) => {
                        for size in sizes {
                            if !extra.contains(&size) {
                                extra.push(size);
                            }
                        }
                        self.sizes_text.clear();
                        self.sizes_error = None;
                    }
                    Err(error) => self.sizes_error = Some(error),
                }
            }
        });
        if let Some(error) = &self.sizes_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if extra != self.settings.extra_sizes {
            self.settings.extra_sizes = extra;
            self.settings_dirty = true;
        }
        ui.add_space(2.0);
    }

    /// One line saying what an export will write, such as "PNG, 2 presets, 3 sizes
    /// (24 files)".
    fn export_summary(&self) -> String {
        let looks = self.export_presets();
        let presets = looks.len().max(1);
        let sizes = self
            .current_preset()
            .map_or(1, |preset| self.settings.sizes(preset).len());
        let files: usize = looks
            .iter()
            .map(|preset| self.settings.sizes(preset).len())
            .sum::<usize>()
            * self.items.iter().filter(|i| i.exportable()).count();
        let mut format = self.settings.format.describe().to_string();
        if self.settings.format == Format::Jpeg {
            format.push_str(&format!(" at quality {}", self.settings.jpeg_quality));
        } else if self.settings.png_size == PngSize::Smallest {
            format.push_str(" in 256 colours");
        }
        let mut parts = vec![format];
        parts.push(if presets == 1 {
            "this preset".into()
        } else {
            format!("{presets} presets")
        });
        if sizes > 1 {
            parts.push(format!("{sizes} sizes"));
        }
        if self.settings.folder_per_preset {
            parts.push("a folder per preset".into());
        }
        let mut summary = parts.join(", ");
        match files {
            0 => {}
            1 => summary.push_str(" (1 file)"),
            _ => summary.push_str(&format!(" ({files} files)")),
        }
        summary
    }

    fn export_options(&mut self, ui: &mut egui::Ui) {
        let mut settings = self.settings.clone();

        ui.horizontal(|ui| {
            ui.radio_value(&mut settings.format, Format::Png, "PNG");
            ui.radio_value(&mut settings.format, Format::Jpeg, "JPEG");
        });
        if settings.format == Format::Png {
            ui.horizontal(|ui| {
                ui.radio_value(&mut settings.png_size, PngSize::Full, "Full colour");
                ui.radio_value(&mut settings.png_size, PngSize::Smallest, "Smallest file");
            });
            ui.small(
                "Smallest keeps up to 256 colours, like TinyPNG: files about 70% smaller, \
                 dithered so gradients stay smooth. Full colour keeps every pixel exactly.",
            );
        }
        if settings.format == Format::Jpeg {
            ui.add(egui::Slider::new(&mut settings.jpeg_quality, 1..=100).text("Quality"));
            colour_field(ui, "Fill", &mut settings.jpeg_fill);
            ui.small(
                "JPEG has no transparency: the fill shows in a circle's corners and \
                 behind a transparent background.",
            );
        }

        ui.add_space(4.0);
        ui.label("Also export with:");
        let current = self.current_preset().map(|p| p.name.clone());
        let names: Vec<String> = self
            .library
            .as_ref()
            .map(|l| l.presets.iter().map(|p| p.name.clone()).collect())
            .unwrap_or_default();
        for name in names.iter().filter(|n| Some(*n) != current.as_ref()) {
            let mut ticked = settings.also_presets.contains(name);
            if ui.checkbox(&mut ticked, name).changed() {
                if ticked {
                    settings.also_presets.push(name.clone());
                } else {
                    settings.also_presets.retain(|n| n != name);
                }
            }
        }

        ui.add_space(4.0);
        ui.small("Sizes are ticked in the Export section, beside the Export buttons.");

        ui.add_space(4.0);
        labelled(ui, "File names", |ui| {
            ui.add(egui::TextEdit::singleline(&mut settings.name_pattern).desired_width(150.0))
        });
        ui.small(format!("Made from {}.", NAME_PARTS.join(", ")));
        if let (Some(item), Some(preset)) = (self.selected_item(), self.current_preset())
            && settings.name_problem().is_none()
        {
            let example = plan_outputs(std::slice::from_ref(&item.path), &[preset], &settings);
            if let Some(first) = example.first().and_then(|outputs| outputs.first()) {
                ui.small(format!("For example: {}", first.path.display()));
            }
        }
        ui.checkbox(&mut settings.folder_per_preset, "A folder for each preset");

        if settings != self.settings {
            self.settings = settings;
            // Saved once the mouse is let go, not on every step of a slider.
            self.settings_dirty = true;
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
                            ItemState::Ready(_) => (item.ready_status().to_owned(), None),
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

    /// Screen pixels per exported pixel at `zoom`.
    fn scale_of(&self, zoom: Zoom) -> f32 {
        match zoom {
            Zoom::Fit => self.fit_scale,
            Zoom::Scale(scale) => scale,
        }
    }

    /// Zooms the preview, keeping the point `focus` (from the middle of the panel, in
    /// points) where it is on screen.
    fn set_zoom(&mut self, zoom: Zoom, focus: Vec2) {
        let zoom = match zoom {
            Zoom::Scale(scale) => Zoom::Scale(scale.clamp(ZOOM_STEPS[0], ZOOM_STEPS[9])),
            Zoom::Fit => Zoom::Fit,
        };
        let change = self.scale_of(zoom) / self.scale_of(self.zoom);
        if change.is_finite() {
            self.pan = focus - (focus - self.pan) * change;
        }
        if zoom == Zoom::Fit {
            self.pan = Vec2::ZERO;
        }
        if zoom != self.zoom {
            self.zoom = zoom;
            self.preview_dirty = true;
        }
    }

    /// The next zoom level in or out (`direction` 1 or -1) from the current one.
    fn zoom_step(&self, direction: i32) -> Zoom {
        let now = self.scale_of(self.zoom);
        let next = if direction > 0 {
            ZOOM_STEPS.iter().find(|&&step| step > now * 1.01)
        } else {
            ZOOM_STEPS.iter().rev().find(|&&step| step < now * 0.99)
        };
        Zoom::Scale(next.copied().unwrap_or(now))
    }

    fn zoom_text(&self) -> String {
        match self.zoom {
            Zoom::Fit => format!("Fit ({:.0}%)", self.fit_scale * 100.0),
            Zoom::Scale(scale) => format!("{:.0}%", scale * 100.0),
        }
    }

    /// Fit, 100%, 200%, - and +, above the preview.
    fn zoom_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let mut zoom = self.zoom;
            if ui
                .selectable_label(zoom == Zoom::Fit, "Fit")
                .on_hover_text("Show the whole picture (Cmd 0)")
                .clicked()
            {
                zoom = Zoom::Fit;
            }
            if ui
                .selectable_label(zoom == Zoom::Scale(1.0), "100%")
                .on_hover_text("One exported pixel to one screen pixel (Cmd 1)")
                .clicked()
            {
                zoom = Zoom::Scale(1.0);
            }
            if ui
                .selectable_label(zoom == Zoom::Scale(2.0), "200%")
                .on_hover_text("Each exported pixel as a sharp 2 x 2 square")
                .clicked()
            {
                zoom = Zoom::Scale(2.0);
            }
            if ui.button("-").on_hover_text("Zoom out (Cmd -)").clicked() {
                zoom = self.zoom_step(-1);
            }
            if ui.button("+").on_hover_text("Zoom in (Cmd +)").clicked() {
                zoom = self.zoom_step(1);
            }
            ui.label(self.zoom_text()).on_hover_text(
                "Exported pixels shown per screen pixel. Below 100% the preview is \
                 smaller than the file; above it, pixels are enlarged as squares.",
            );
            if zoom != self.zoom {
                self.set_zoom(zoom, Vec2::ZERO);
            }
        });
    }

    fn preview_area(&mut self, ui: &mut egui::Ui) {
        self.zoom_bar(ui);
        let view = ui.available_rect_before_wrap().shrink(12.0);
        let response = ui.allocate_rect(view, Sense::click_and_drag());
        let message = match self.selected_item().map(|item| &item.state) {
            None => "Add photos, or drop them here.",
            Some(ItemState::Waiting) => "Finding the person…",
            Some(ItemState::Failed(_)) => "This photo couldn't be opened.",
            Some(ItemState::Ready(_)) => "Nothing to show for this photo.",
        };
        let Some(canvas) = self
            .current_preset()
            .map(|preset| vec2(preset.width as f32, preset.height as f32))
        else {
            ui.put(view, egui::Label::new(message));
            return;
        };

        // The picture's size on screen, in points, and where it sits.
        let pixels_per_point = ui.ctx().pixels_per_point();
        let fit = (view.width() / canvas.x)
            .min(view.height() / canvas.y)
            .max(0.0);
        self.fit_scale = fit * pixels_per_point;
        let points_per_pixel = self.scale_of(self.zoom) / pixels_per_point;
        let size = canvas * points_per_pixel;
        let room = ((size - view.size()) / 2.0).max(Vec2::ZERO);
        self.pan = self.pan.clamp(-room, room);
        let rect = Rect::from_center_size(view.center() + self.pan, size);
        self.preview_rect = Some(rect);

        // Render at the size shown, in screen pixels, up to the preset's own size. While
        // the size is changing (the window being resized), draw quick drafts.
        let shown = (size.max_elem() * pixels_per_point).round() as u32;
        let edge = shown
            .min(canvas.max_elem() as u32)
            .clamp(16, MAX_PREVIEW_EDGE);
        if edge != self.preview_edge {
            self.preview_edge = edge;
            self.preview_dirty = true;
            self.moving |= self.preview.is_some();
        }

        let Some(texture) = &self.preview else {
            ui.put(view, egui::Label::new(message));
            return;
        };
        let painter = ui.painter_at(view);
        paint_checkerboard(&painter, rect, view);
        painter.image(
            texture.id(),
            rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        if self.touching_up.is_some() {
            self.touch_up_on_preview(ui, &response, view);
            return;
        }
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
        if drag != Vec2::ZERO {
            nudge.x += drag.x / rect.width();
            nudge.y += drag.y / rect.height();
            changed = true;
        }
        if response.hovered() {
            let (scroll, pinch, pointer) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
            if self.zoom == Zoom::Fit {
                // Fitted: scroll and pinch resize the person.
                let factor = pinch * (scroll.y * 0.002).exp();
                if (factor - 1.0).abs() > f32::EPSILON {
                    nudge.zoom = (nudge.zoom * factor).clamp(0.5, 2.0);
                    changed = true;
                }
            } else {
                // Zoomed: scroll looks around, and pinch zooms the view at the pointer.
                self.pan += scroll;
                if (pinch - 1.0).abs() > f32::EPSILON {
                    let focus = pointer.map_or(Vec2::ZERO, |p| p - view.center());
                    let scale = self.scale_of(self.zoom) * pinch;
                    self.set_zoom(Zoom::Scale(scale), focus);
                }
            }
        }
        if changed {
            self.set_nudge(nudge);
        }
    }

    /// Asks the worker for the selected photo at full size once it's ready, and lets go of
    /// the full-size copy of any other photo.
    fn request_detail(&mut self) {
        let selected = self
            .selected_item()
            .filter(|item| item.prepared().is_some())
            .map(|item| item.path.clone());
        if self.detail.as_ref().map(|(path, _)| path) != selected.as_ref() {
            self.detail = None;
            self.detail_mask = None;
        }
        if let Some(path) = selected.filter(|path| self.detail_requested.as_ref() != Some(path)) {
            let _ = self.worker.send(Request::Detail(path.clone()));
            self.detail_requested = Some(path);
        }
    }

    /// Up and down arrows move through the list when no control has the keyboard.
    fn keyboard(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let (fit, actual, zoom_in, zoom_out) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND, Key::Num0),
                i.consume_key(Modifiers::COMMAND, Key::Num1),
                i.consume_key(Modifiers::COMMAND, Key::Plus)
                    | i.consume_key(Modifiers::COMMAND, Key::Equals),
                i.consume_key(Modifiers::COMMAND, Key::Minus),
            )
        });
        let zoom = if fit {
            Some(Zoom::Fit)
        } else if actual {
            Some(Zoom::Scale(1.0))
        } else if zoom_in {
            Some(self.zoom_step(1))
        } else if zoom_out {
            Some(self.zoom_step(-1))
        } else {
            None
        };
        if let Some(zoom) = zoom {
            self.set_zoom(zoom, Vec2::ZERO);
        }

        if self.items.is_empty() || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        // Shift Cmd Z first: Cmd Z on its own would match it too. Touching up has its
        // own history; otherwise it's the photo's position, edge and colour.
        let (redo, undo) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z),
                i.consume_key(Modifiers::COMMAND, Key::Z),
            )
        });
        match (self.touching_up.is_some(), redo, undo) {
            (true, true, _) => self.redo(),
            (true, false, true) => self.undo(),
            (false, true, _) => self.redo_placing(),
            (false, false, true) => self.undo_placing(),
            _ => {}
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
        self.request_detail();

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
                if self.editor.is_some() {
                    egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui));
                    return;
                }
                // Export is the main action, so it always stays in view: the rest scrolls
                // in the room left above it (its height is measured each frame).
                let room = (ui.available_height() - self.export_height).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(room)
                    .show(ui, |ui| self.controls(ui));
                let top = ui.cursor().top();
                ui.separator();
                self.export_section(ui);
                let height = ui.cursor().top() - top;
                if (height - self.export_height).abs() > 0.5 {
                    self.export_height = height;
                    ui.ctx().request_repaint();
                }
            });
        egui::Panel::right("photos")
            .resizable(false)
            .exact_size(250.0)
            .show(ui, |ui| self.photo_list(ui));
        egui::CentralPanel::default().show(ui, |ui| self.preview_area(ui));
        self.options_window(&ctx);

        // Ticking "Show removed parts", holding Option or checking on another background.
        if self.touch_up_view(&ctx) != self.preview_view {
            self.preview_dirty = true;
        }
        // Once the photo stops moving, replace a draft preview with a full one.
        if self.preview_dirty || (self.preview_is_draft && !self.moving) {
            self.refresh_preview(&ctx);
            ctx.request_repaint();
        }
        self.moving = false;
        self.end_steps(&ctx);
        let mouse_up = !ctx.input(|i| i.pointer.any_down());
        if self.settings_dirty && mouse_up {
            self.save_settings();
        }
        let photos_unsaved = self.batch_unsaved || self.items.iter().any(|item| item.unsaved);
        if photos_unsaved && mouse_up {
            self.save_photos();
        }
        if self.refresh_thumbs(&ctx) {
            ctx.request_repaint();
        }
    }
}

/// Grey squares behind the picture, showing through where it's transparent. Only the
/// part inside `visible` is painted, so a picture zoomed far in stays quick to draw.
fn paint_checkerboard(painter: &egui::Painter, rect: Rect, visible: Rect) {
    const CELL: f32 = 12.0;
    let shown = rect.intersect(visible);
    if !shown.is_positive() {
        return;
    }
    painter.rect_filled(shown, 0.0, Color32::from_gray(205));
    let first = ((shown.min - rect.min) / CELL).floor();
    let last = ((shown.max - rect.min) / CELL).ceil();
    for row in first.y as i32..last.y as i32 {
        for col in first.x as i32..last.x as i32 {
            if (row + col) % 2 == 0 {
                let min = rect.min + vec2(col as f32, row as f32) * CELL;
                let cell = Rect::from_min_size(min, vec2(CELL, CELL)).intersect(shown);
                painter.rect_filled(cell, 0.0, Color32::from_gray(175));
            }
        }
    }
}

/// A label with a control beside it, linked so screen readers (and the UI tests) can
/// find the control by the label's text.
fn labelled(
    ui: &mut egui::Ui,
    text: &str,
    control: impl FnOnce(&mut egui::Ui) -> egui::Response,
) -> egui::Response {
    ui.horizontal(|ui| {
        let label = ui.label(text);
        control(ui).labelled_by(label.id)
    })
    .inner
}

/// A colour button and a hex field (brand colours usually come as hex codes). Returns
/// true if the colour changed.
fn colour_field(ui: &mut egui::Ui, text: &str, colour: &mut Color) -> bool {
    ui.horizontal(|ui| {
        let label = ui.label(text);
        let mut changed = false;
        let mut rgb = colour.0;
        if ui
            .color_edit_button_srgb(&mut rgb)
            .labelled_by(label.id)
            .changed()
        {
            *colour = Color(rgb);
            changed = true;
        }
        // The text being typed is kept between frames, as it isn't a colour until it's
        // finished; once the field loses focus it shows the colour again.
        let id = label.id.with("hex");
        let mut hex = ui
            .data_mut(|d| d.get_temp::<String>(id))
            .unwrap_or_else(|| colour.to_string());
        let response = ui
            .add(egui::TextEdit::singleline(&mut hex).desired_width(70.0))
            .labelled_by(label.id);
        if response.changed()
            && let Ok(typed) = hex.parse::<Color>()
            && typed != *colour
        {
            *colour = typed;
            changed = true;
        }
        if !response.has_focus() {
            hex = colour.to_string();
        }
        ui.data_mut(|d| d.insert_temp(id, hex));
        changed
    })
    .inner
}

/// A paler version of `colour`, as the other end of a new gradient.
fn lighter(colour: Color) -> Color {
    Color(colour.0.map(|c| c + (255 - c) / 2))
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests;
