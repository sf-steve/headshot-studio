//! UI tests that drive the real `Studio` through egui's test harness: clicks, drags and
//! scrolls go through the same input path as the mouse.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Vec2, accesskit::Role, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::*;

const WINDOW: Vec2 = vec2(1280.0, 800.0);
/// Middle of the preview area (between the 300px controls and the 250px photo list).
const PREVIEW_CENTRE: Pos2 = pos2(665.0, 400.0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("headshot-app-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Steps the UI until `done` holds, giving the worker thread time to reply.
fn wait_until(
    harness: &mut Harness<'_, Studio>,
    what: &str,
    timeout: Duration,
    done: impl Fn(&Studio) -> bool,
) {
    let started = Instant::now();
    while !done(harness.state()) {
        assert!(started.elapsed() < timeout, "timed out waiting for {what}");
        harness.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    harness.run_steps(2);
}

fn studio_without_model(dir: &Path) -> Harness<'static, Studio> {
    let dir = dir.to_owned();
    Harness::builder()
        .with_size(WINDOW)
        .build_eframe(move |cc| {
            Studio::new(
                &cc.egui_ctx,
                dir.join("no-model.onnx"),
                Some(dir.join("presets.json")),
                Some(dir.join("settings.json")),
                None,
                Duration::from_secs(60),
            )
        })
}

#[test]
fn the_window_icon_is_a_square_image_with_transparent_corners() {
    let icon = window_icon().expect("the built-in icon should decode");
    assert_eq!(icon.width, icon.height);
    assert!(icon.width >= 256, "too small for the Dock: {}", icon.width);
    let alpha = |x: u32, y: u32| icon.rgba[((y * icon.width + x) * 4 + 3) as usize];
    let last = icon.width - 1;
    for (x, y) in [(0, 0), (last, 0), (0, last), (last, last)] {
        assert_eq!(alpha(x, y), 0, "corner ({x}, {y}) should be transparent");
    }
    assert_eq!(alpha(icon.width / 2, icon.height / 2), 255);
}

#[test]
fn starts_with_seeded_presets_and_explains_a_missing_model() {
    let dir = temp_dir("start");
    let mut harness = studio_without_model(&dir);
    wait_until(
        &mut harness,
        "the model to fail",
        Duration::from_secs(10),
        |s| matches!(s.model, ModelState::Failed(_)),
    );

    harness.get_by_label("Add photos, or drop them here.");
    harness.get_by_label("Preset");
    assert_eq!(
        harness.state().current_preset().map(|p| p.name.as_str()),
        Some("Navy")
    );
    let error = harness.get_by_label_contains("Model unavailable");
    assert!(format!("{error:?}").contains("fetch-model"));
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn adds_each_photo_once_skips_other_files_and_lists_failures() {
    let dir = temp_dir("add");
    let photos = dir.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::write(photos.join("broken.jpg"), b"not a photo").unwrap();
    std::fs::write(photos.join("notes.txt"), b"not a photo either").unwrap();

    let mut harness = studio_without_model(&dir);
    // The folder, plus the same photo again directly: it should only appear once.
    harness
        .state_mut()
        .add(vec![photos.clone(), photos.join("broken.jpg")]);
    assert_eq!(harness.state().items.len(), 1);
    assert_eq!(harness.state().selected, Some(0));

    wait_until(
        &mut harness,
        "the photo to fail",
        Duration::from_secs(10),
        |s| matches!(s.items[0].state, ItemState::Failed(_)),
    );
    harness.get_by_label("broken.jpg");
    harness.get_by_label_contains("Failed:");
    harness.get_by_label("This photo couldn't be opened.");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Clicks the button (or radio button) with this text, then lets the UI settle.
fn click(harness: &mut Harness<'_, Studio>, text: &str) {
    harness.get_by_label(text).click();
    harness.run_steps(3);
}

/// Replaces the text in the text field labelled `label`.
fn retype(harness: &mut Harness<'_, Studio>, label: &str, text: &str) {
    let field = harness.get_by_role_and_label(Role::TextInput, label);
    field.focus();
    harness.run_steps(1);
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness
        .get_by_role_and_label(Role::TextInput, label)
        .type_text(text);
    harness.run_steps(3);
}

fn preset_names(harness: &Harness<'_, Studio>) -> Vec<String> {
    let library = harness.state().library.as_ref().unwrap();
    library.presets.iter().map(|p| p.name.clone()).collect()
}

fn names_on_disk(dir: &Path) -> Vec<String> {
    let library = PresetLibrary::load(&dir.join("presets.json")).unwrap();
    library.presets.into_iter().map(|p| p.name).collect()
}

#[test]
fn editing_a_preset_shows_at_once_and_cancel_puts_it_back() {
    let dir = temp_dir("edit-cancel");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);

    click(&mut harness, "Edit");
    assert!(harness.state().editor.is_some());
    harness.get_by_label("Edit preset");
    // Photos and export are hidden while editing.
    assert!(harness.query_by_label("Add photos…").is_none());

    click(&mut harness, "Circle");
    click(&mut harness, "Gradient");
    retype(&mut harness, "To", "#ff8800");
    let preset = harness.state().current_preset().unwrap().clone();
    assert!(preset.circle, "the change applies straight away");
    assert!(
        matches!(preset.background, Background::Gradient { to, .. } if to == Color([0xff, 0x88, 0x00])),
        "typed colour should be used: {:?}",
        preset.background
    );
    assert!(matches!(
        harness.state().backdrop,
        Ok(Backdrop::Gradient { .. })
    ));

    click(&mut harness, "Cancel");
    assert!(harness.state().editor.is_none());
    let preset = harness.state().current_preset().unwrap();
    assert!(!preset.circle);
    assert!(matches!(preset.background, Background::Solid { .. }));
    assert!(matches!(harness.state().backdrop, Ok(Backdrop::Solid(_))));
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn saved_changes_reach_the_presets_file() {
    let dir = temp_dir("edit-save");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);

    click(&mut harness, "Edit");
    retype(&mut harness, "Name", "  Brand blue ");
    click(&mut harness, "Circle");
    click(&mut harness, "Save");
    assert!(harness.state().editor.is_none());

    let saved = PresetLibrary::load(&dir.join("presets.json")).unwrap();
    let brand = saved
        .find("Brand blue")
        .expect("renamed, with spaces trimmed");
    assert!(brand.circle);
    assert_eq!(saved.presets.len(), 4);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn new_and_duplicated_presets_need_their_own_name_and_cancel_removes_them() {
    let dir = temp_dir("edit-new");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    let before = preset_names(&harness);

    click(&mut harness, "New");
    harness.get_by_label("New preset");
    assert_eq!(preset_names(&harness).len(), before.len() + 1);
    click(&mut harness, "Cancel");
    assert_eq!(preset_names(&harness), before);
    assert_eq!(
        harness.state().preset,
        0,
        "back to the preset selected before"
    );

    // A copy of Navy, renamed to clash with another preset: refused until renamed.
    click(&mut harness, "Duplicate");
    assert_eq!(harness.state().current_preset().unwrap().name, "Navy copy");
    retype(&mut harness, "Name", "navy CIRCLE");
    click(&mut harness, "Save");
    assert!(
        harness.state().editor.is_some(),
        "a clashing name must not save"
    );
    harness.get_by_label("Another preset already has this name.");
    assert_eq!(names_on_disk(&dir), before, "nothing written yet");

    retype(&mut harness, "Name", "Navy wide");
    click(&mut harness, "Save");
    assert!(harness.state().editor.is_none());
    let saved = names_on_disk(&dir);
    assert_eq!(saved.len(), before.len() + 1);
    assert_eq!(
        saved[1], "Navy wide",
        "a copy goes right after its original"
    );
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn delete_asks_first_and_keeps_the_last_preset() {
    let dir = temp_dir("delete");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);

    click(&mut harness, "Delete");
    click(&mut harness, "Keep it");
    assert_eq!(preset_names(&harness).len(), 4);

    for remaining in (1..4).rev() {
        click(&mut harness, "Delete");
        click(&mut harness, "Delete it");
        assert_eq!(names_on_disk(&dir).len(), remaining);
    }
    // One left: Delete is greyed out, so clicking it does nothing.
    click(&mut harness, "Delete");
    assert!(!harness.state().confirm_delete);
    assert_eq!(preset_names(&harness).len(), 1);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_image_background_is_copied_beside_the_presets_and_drawn() {
    let dir = temp_dir("image");
    let source = dir.join("downloads");
    std::fs::create_dir_all(&source).unwrap();
    let red = image::RgbImage::from_pixel(30, 20, image::Rgb([210, 20, 20]));
    red.save(source.join("brand wall.png")).unwrap();
    std::fs::write(source.join("broken.png"), b"not an image").unwrap();

    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    click(&mut harness, "Edit");
    harness
        .state_mut()
        .set_background_image(&source.join("broken.png"));
    harness.run_steps(2);
    harness.get_by_label_contains("That image can't be used");

    // What "Image" and "Choose another…" do after the file dialog.
    harness
        .state_mut()
        .set_background_image(&source.join("brand wall.png"));
    harness.run_steps(3);
    let Backdrop::Pattern { image, fit } = harness.state().backdrop.clone().unwrap() else {
        panic!("expected an image backdrop");
    };
    assert_eq!(image.get_pixel(0, 0).0, [210, 20, 20]);
    assert_eq!(fit, PatternFit::Cover, "a new image fills the picture");

    // Switching to a colour and back brings the image back without asking again.
    click(&mut harness, "Colour");
    click(&mut harness, "Image");
    assert!(matches!(
        harness.state().backdrop,
        Ok(Backdrop::Pattern { .. })
    ));
    click(&mut harness, "Repeat");
    click(&mut harness, "Save");

    // The original can go; the presets keep their own copy.
    std::fs::remove_dir_all(&source).unwrap();
    let saved = PresetLibrary::load(&dir.join("presets.json")).unwrap();
    let navy = saved.find("Navy").unwrap();
    assert_eq!(
        navy.background,
        Background::Pattern {
            image: PathBuf::from("backgrounds/brand wall.png"),
            fit: PatternFit::Tile,
        }
    );
    assert!(Backdrop::from_background(&navy.background, saved.base_dir()).is_ok());
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn export_options_are_remembered_between_runs() {
    let dir = temp_dir("export-options");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    harness.get_by_label("PNG, this preset");

    click(&mut harness, "Export options…");
    click(&mut harness, "JPEG");
    click(&mut harness, "Sunrise");
    click(&mut harness, "A folder for each preset");
    retype(&mut harness, "Extra sizes", "2000, 400");
    retype(&mut harness, "File names", "{photo} {preset} {size}");
    click(&mut harness, "Done");
    assert!(!harness.state().options_open);
    harness.get_by_label("JPEG at quality 90, 2 presets, 3 sizes, a folder per preset");
    let chosen = harness.state().settings.clone();
    assert_eq!(chosen.format, Format::Jpeg);
    assert_eq!(chosen.extra_sizes, [2000, 400]);
    assert_eq!(chosen.also_presets, ["Sunrise"]);
    drop(harness);

    // A new session starts with the same choices.
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    assert_eq!(harness.state().settings, chosen);
    assert_eq!(harness.state().sizes_text, "2000, 400");
    harness.get_by_label("JPEG at quality 90, 2 presets, 3 sizes, a folder per preset");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_sizes_or_file_names_stop_export_and_say_why() {
    let dir = temp_dir("export-problems");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    click(&mut harness, "Export options…");
    assert!(harness.state().can_export());

    retype(&mut harness, "Extra sizes", "2000, big");
    harness.get_by_label("'big' isn't a whole number of pixels.");
    assert!(!harness.state().can_export());
    retype(&mut harness, "Extra sizes", "2000");
    assert!(harness.state().can_export());

    retype(&mut harness, "File names", "{preset}-{date}");
    harness.get_by_label_contains("File names need {photo}");
    assert!(!harness.state().can_export());
    retype(&mut harness, "File names", "{photo}-{date}");
    harness.get_by_label_contains("{date} isn't something a file name can use");
    retype(&mut harness, "File names", "{photo}");
    assert!(harness.state().can_export());
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unreadable_settings_fall_back_to_the_defaults_and_say_so() {
    let dir = temp_dir("bad-settings");
    std::fs::write(dir.join("settings.json"), "{ not json").unwrap();
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    assert_eq!(harness.state().settings, ExportSettings::default());
    harness.get_by_label_contains("The export settings couldn't be read");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn presets_shared_by_one_person_can_be_imported_by_another() {
    let (mine, theirs) = (temp_dir("share-mine"), temp_dir("share-theirs"));

    // Mine: Navy made red, plus an image preset of my own.
    let mut harness = studio_without_model(&mine);
    harness.run_steps(2);
    let wall = mine.join("wall.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([20, 160, 90]))
        .save(&wall)
        .unwrap();
    click(&mut harness, "Edit");
    retype(&mut harness, "Colour", "#cc2222");
    click(&mut harness, "Save");
    click(&mut harness, "New");
    retype(&mut harness, "Name", "Brand wall");
    harness.state_mut().set_background_image(&wall);
    harness.run_steps(2); // let the layout settle before clicking
    click(&mut harness, "Save");
    assert!(harness.state().editor.is_none());
    // What "Share presets…" does after the save dialog.
    let shared = mine.join("headshot-presets.zip");
    harness.state_mut().share_presets_to(&shared);
    harness.run_steps(2);
    harness.get_by_label_contains("Saved 5 presets to headshot-presets.zip");
    drop(harness);
    std::fs::remove_file(&wall).unwrap(); // the shared file must carry its own copy

    // Theirs: the same four starting presets, so four would be replaced.
    let mut harness = studio_without_model(&theirs);
    harness.run_steps(2);
    harness.state_mut().import_presets_from(&shared);
    harness.run_steps(2);
    harness.get_by_label("Importing replaces your presets: Navy, Sunrise, Dots, Navy circle.");
    click(&mut harness, "Don't import");
    assert!(harness.state().pending_import.is_none());
    assert_eq!(preset_names(&harness).len(), 4, "nothing imported");

    harness.state_mut().import_presets_from(&shared);
    harness.run_steps(2);
    click(&mut harness, "Replace them");
    harness.get_by_label("Imported 5 presets (1 new, 4 replaced).");
    let saved = PresetLibrary::load(&theirs.join("presets.json")).unwrap();
    assert_eq!(
        saved.find("Navy").unwrap().background,
        Background::Solid {
            color: Color([0xcc, 0x22, 0x22])
        },
        "the replaced preset is mine now"
    );
    let brand = saved.find("Brand wall").unwrap();
    let Ok(Backdrop::Pattern { image, .. }) =
        Backdrop::from_background(&brand.background, saved.base_dir())
    else {
        panic!("the image came along: {:?}", brand.background)
    };
    assert_eq!(image.get_pixel(0, 0).0, [20, 160, 90]);
    // Navy was on screen, so the screen shows the imported version.
    assert!(matches!(
        harness.state().backdrop,
        Ok(Backdrop::Solid(Color([0xcc, 0x22, 0x22])))
    ));
    drop(harness);
    std::fs::remove_dir_all(&mine).unwrap();
    std::fs::remove_dir_all(&theirs).unwrap();
}

#[test]
fn a_file_that_isnt_shared_presets_is_refused_with_a_reason() {
    let dir = temp_dir("share-bad");
    std::fs::write(dir.join("holiday.zip"), b"not a zip at all").unwrap();
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    harness
        .state_mut()
        .import_presets_from(&dir.join("holiday.zip"));
    harness.run_steps(2);
    harness.get_by_label_contains("Couldn't import");
    harness.get_by_label_contains("isn't a shared presets file");
    assert_eq!(preset_names(&harness).len(), 4);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Drives a batch session with the real model and writes screenshots. Needs the model
/// file and a folder of headshots, so it only runs when asked:
///
///     HEADSHOT_TEST_FOLDER=/path/to/headshots HEADSHOT_TEST_OUT=/tmp/shots \
///       cargo test --release -p headshot-studio -- --ignored --nocapture
#[test]
#[ignore = "needs the model and HEADSHOT_TEST_FOLDER; run with --ignored"]
fn drive_a_batch_session_end_to_end() {
    let folder: PathBuf = std::env::var_os("HEADSHOT_TEST_FOLDER")
        .expect("set HEADSHOT_TEST_FOLDER to a folder of headshots")
        .into();
    let out: PathBuf =
        std::env::var_os("HEADSHOT_TEST_OUT").map_or_else(|| temp_dir("shots"), PathBuf::from);
    std::fs::create_dir_all(&out).unwrap();
    let scratch = temp_dir("session");
    let shot = |harness: &mut Harness<'_, Studio>, name: &str| {
        let path = out.join(format!("{name}.png"));
        harness.render().unwrap().save(&path).unwrap();
        println!("screenshot: {}", path.display());
    };

    let cache = scratch.join("masks");
    let presets = scratch.join("presets.json");
    let mut harness = Harness::builder()
        .with_size(WINDOW)
        .wgpu()
        .build_eframe(|cc| {
            Studio::new(
                &cc.egui_ctx,
                default_model_path(),
                Some(presets.clone()),
                Some(scratch.join("settings.json")),
                Some(MaskCache::new(cache.clone(), &default_model_path())),
                // Short, so the session can check the model is unloaded when idle.
                Duration::from_secs(2),
            )
        });
    wait_until(&mut harness, "the model", Duration::from_secs(60), |s| {
        matches!(s.model, ModelState::Ready(_) | ModelState::Resting)
    });

    // Add the folder: the same call "Add folder…" and drag-and-drop make.
    harness.state_mut().add(vec![folder.clone()]);
    let count = harness.state().items.len();
    assert!(count >= 3, "need at least three photos in the folder");
    wait_until(
        &mut harness,
        "every photo",
        Duration::from_secs(20 * count as u64),
        |s| {
            s.items
                .iter()
                .all(|i| !matches!(i.state, ItemState::Waiting) && !i.thumb_dirty)
        },
    );
    shot(&mut harness, "1-batch-loaded");

    // Select the second photo by clicking its name, then drag it down.
    let second = file_name(&harness.state().items[1].path);
    harness.get_by_label(&second).click();
    harness.run_steps(3);
    assert_eq!(harness.state().selected, Some(1));
    harness.drag_at(PREVIEW_CENTRE);
    harness.step();
    for i in 1..=10 {
        harness.hover_at(PREVIEW_CENTRE + vec2(0.0, i as f32 * 6.0));
        harness.step();
    }
    // While dragging, the preview is a quick draft without edge cleaning.
    assert!(harness.state().preview_is_draft);
    harness.drop_at(PREVIEW_CENTRE + vec2(0.0, 60.0));
    harness.run_steps(3);
    assert!(
        !harness.state().preview_is_draft,
        "the preview should be redrawn in full once the drag ends"
    );
    let nudges: Vec<Nudge> = harness.state().items.iter().map(|i| i.nudge).collect();
    assert!(nudges[1].y > 0.03, "drag didn't move the selected photo");
    assert!(
        nudges
            .iter()
            .enumerate()
            .all(|(i, n)| i == 1 || *n == Nudge::default()),
        "other photos must keep their own positions"
    );

    // Down arrow moves to the next photo.
    harness.key_press(egui::Key::ArrowDown);
    harness.run_steps(3);
    assert_eq!(harness.state().selected, Some(2));

    // Change the preset for the whole batch.
    harness.get_by_label("Preset").click();
    harness.run_steps(4);
    harness.get_by_label("Dots").click();
    wait_until(
        &mut harness,
        "thumbnails to redraw",
        Duration::from_secs(10),
        |s| s.items.iter().all(|i| !i.thumb_dirty),
    );
    shot(&mut harness, "2-dots-adjusted");

    // Export all: everything after the folder dialog.
    let exported = out.join("exported");
    let _ = std::fs::remove_dir_all(&exported);
    std::fs::create_dir_all(&exported).unwrap();
    let exportable = harness
        .state()
        .items
        .iter()
        .filter(|i| i.exportable())
        .count();
    harness.state_mut().export_all_to(&exported);
    wait_until(
        &mut harness,
        "the export",
        Duration::from_secs(10 * count as u64),
        |s| matches!(s.export, ExportState::Finished { .. }),
    );
    let files = std::fs::read_dir(&exported).unwrap().count();
    assert_eq!(files, exportable);
    harness.get_by_label_contains(&format!("Saved {exportable} images"));
    shot(&mut harness, "3-exported");

    // Again as JPEG, with a second preset and an extra size, a folder per preset.
    click(&mut harness, "Export options…");
    click(&mut harness, "JPEG");
    click(&mut harness, "Navy circle");
    click(&mut harness, "A folder for each preset");
    retype(&mut harness, "Extra sizes", "300");
    shot(&mut harness, "3b-export-options");
    click(&mut harness, "Done");
    let options = out.join("exported-options");
    let _ = std::fs::remove_dir_all(&options);
    harness.state_mut().export_all_to(&options);
    wait_until(
        &mut harness,
        "the second export",
        Duration::from_secs(10 * count as u64),
        |s| matches!(s.export, ExportState::Finished { .. }),
    );
    shot(&mut harness, "3c-exported-options");
    let mut files = Vec::new();
    for folder in ["Dots", "Navy circle"] {
        for entry in std::fs::read_dir(options.join(folder)).unwrap() {
            files.push(entry.unwrap().path());
        }
    }
    assert_eq!(files.len(), exportable * 2 * 2, "{files:?}");
    assert!(files.iter().all(|f| f.extension().unwrap() == "jpg"));
    let small: Vec<_> = files
        .iter()
        .filter(|f| f.to_string_lossy().ends_with("-300x300.jpg"))
        .collect();
    assert_eq!(small.len(), exportable * 2);
    assert_eq!(image::image_dimensions(small[0]).unwrap(), (300, 300));

    // Edit the preset: the preview follows at once. Then put it back.
    click(&mut harness, "Edit");
    click(&mut harness, "Gradient");
    click(&mut harness, "Circle");
    harness.run_steps(4);
    assert!(!harness.state().preview_dirty);
    shot(&mut harness, "4-editing");

    // An image background, scaled to fill the picture: wide stripes, so the cover crop
    // shows.
    let stripes = scratch.join("stripes.png");
    image::RgbImage::from_fn(900, 300, |x, _| {
        let band = (x / 60) % 2 == 0;
        image::Rgb(if band { [40, 90, 160] } else { [230, 200, 60] })
    })
    .save(&stripes)
    .unwrap();
    harness.state_mut().set_background_image(&stripes);
    harness.run_steps(4);
    assert!(matches!(
        harness.state().backdrop,
        Ok(Backdrop::Pattern { .. })
    ));
    shot(&mut harness, "5-image-background");
    click(&mut harness, "Cancel");

    // Share the presets, then import them again: every name clashes, so it asks first.
    let shared = out.join("headshot-presets.zip");
    harness.state_mut().share_presets_to(&shared);
    harness.state_mut().import_presets_from(&shared);
    harness.run_steps(3);
    harness.get_by_label_contains("Importing replaces your presets");
    shot(&mut harness, "6-import-asks-first");
    click(&mut harness, "Replace them");
    harness.get_by_label_contains("Imported 4 presets (0 new, 4 replaced)");

    // With nothing left to do, the model is unloaded to give its memory back.
    wait_until(
        &mut harness,
        "the model to be unloaded",
        Duration::from_secs(10),
        |s| matches!(s.model, ModelState::Resting),
    );
    harness.get_by_label_contains("Model unloaded to save memory");

    // A photo added after that loads the model again. Copied with its masks cleared, so
    // the model really has to run.
    std::fs::remove_dir_all(&cache).unwrap();
    let first = harness.state().items[0].path.clone();
    let late = scratch.join(format!("added-later-{}", file_name(&first)));
    std::fs::copy(&first, &late).unwrap();
    harness.state_mut().add(vec![late.clone()]);
    wait_until(
        &mut harness,
        "the photo added after the unload",
        Duration::from_secs(60),
        |s| {
            s.items
                .iter()
                .any(|i| i.path == late && !matches!(i.state, ItemState::Waiting))
        },
    );
    let added = harness.state().items.iter().find(|i| i.path == late);
    match added.map(|i| &i.state) {
        Some(ItemState::Ready(_)) => {}
        Some(ItemState::Failed(error)) => panic!("the reloaded model failed: {error}"),
        _ => panic!("the photo added later is missing"),
    }
    assert!(matches!(harness.state().model, ModelState::Ready(_)));
    harness.run_steps(2);
    shot(&mut harness, "7-reloaded-after-unload");
    drop(harness);
    std::fs::remove_dir_all(&scratch).unwrap();
}
