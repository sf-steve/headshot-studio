//! UI tests that drive the real `Studio` through egui's test harness: clicks, drags and
//! scrolls go through the same input path as the mouse.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Vec2, pos2, vec2};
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
                None,
                Duration::from_secs(60),
            )
        })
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
    harness.get_by_label_contains(&format!("Saved {exportable} PNGs"));
    shot(&mut harness, "3-exported");

    // With nothing left to do, the model is unloaded to give its memory back.
    wait_until(
        &mut harness,
        "the model to be unloaded",
        Duration::from_secs(10),
        |s| matches!(s.model, ModelState::Resting),
    );
    harness.get_by_label_contains("Model unloaded to save memory");
    drop(harness);
    std::fs::remove_dir_all(&scratch).unwrap();
}
