//! UI tests that drive the real `Studio` through egui's test harness: clicks, drags and
//! scrolls go through the same input path as the mouse.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Vec2, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::*;

const WINDOW: Vec2 = vec2(1120.0, 780.0);
/// Middle of the preview area (right of the 290px controls panel).
const PREVIEW_CENTRE: Pos2 = pos2(705.0, 390.0);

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
    harness.step();
}

#[test]
fn starts_with_seeded_presets_and_explains_a_missing_model() {
    let dir = temp_dir("start");
    let mut harness = Harness::builder().with_size(WINDOW).build_eframe(|cc| {
        Studio::new(
            &cc.egui_ctx,
            dir.join("no-model.onnx"),
            Some(dir.join("presets.json")),
        )
    });
    wait_until(
        &mut harness,
        "the model to fail",
        Duration::from_secs(10),
        |s| matches!(s.model, ModelState::Failed(_)),
    );

    harness.get_by_label("Open a photo, or drop one here.");
    harness.get_by_label("Preset");
    assert_eq!(
        harness.state().current_preset_name().as_deref(),
        Some("Navy")
    );
    let error = harness.get_by_label_contains("Model unavailable");
    assert!(format!("{error:?}").contains("fetch-model"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Drives a whole session with the real model and writes screenshots. Needs the model
/// file and a photo, so it only runs when asked:
///
///     HEADSHOT_TEST_PHOTO=/path/to/headshot.jpg HEADSHOT_TEST_OUT=/tmp/shots \
///       cargo test --release -p headshot-studio -- --ignored --nocapture
#[test]
#[ignore = "needs the model and HEADSHOT_TEST_PHOTO; run with --ignored"]
fn drive_a_session_end_to_end() {
    let photo: PathBuf = std::env::var_os("HEADSHOT_TEST_PHOTO")
        .expect("set HEADSHOT_TEST_PHOTO to a headshot")
        .into();
    let out: PathBuf =
        std::env::var_os("HEADSHOT_TEST_OUT").map_or_else(|| temp_dir("shots"), PathBuf::from);
    std::fs::create_dir_all(&out).unwrap();
    let presets = temp_dir("presets").join("presets.json");
    let shot = |harness: &mut Harness<'_, Studio>, name: &str| {
        let path = out.join(format!("{name}.png"));
        harness.render().unwrap().save(&path).unwrap();
        println!("screenshot: {}", path.display());
    };

    let mut harness = Harness::builder()
        .with_size(WINDOW)
        .wgpu()
        .build_eframe(|cc| Studio::new(&cc.egui_ctx, default_model_path(), Some(presets.clone())));
    wait_until(&mut harness, "the model", Duration::from_secs(60), |s| {
        matches!(s.model, ModelState::Ready)
    });

    // Open: the same call the file picker and drag-and-drop make.
    harness.state_mut().open(photo.clone());
    wait_until(
        &mut harness,
        "segmentation",
        Duration::from_secs(120),
        |s| s.photo.is_some() && s.preview.is_some(),
    );
    shot(&mut harness, "1-opened");

    // Switch preset through the combo box.
    harness.get_by_label("Preset").click();
    harness.run_steps(4); // the popup opens over the next frames
    harness.get_by_label("Sunrise").click();
    harness.run_steps(4);
    assert_eq!(
        harness.state().current_preset_name().as_deref(),
        Some("Sunrise")
    );
    shot(&mut harness, "2-sunrise");

    // Drag the preview right and down, then scroll to shrink.
    harness.drag_at(PREVIEW_CENTRE);
    harness.step();
    for i in 1..=10 {
        harness.hover_at(PREVIEW_CENTRE + vec2(i as f32 * 8.0, i as f32 * 4.0));
        harness.step();
    }
    harness.drop_at(PREVIEW_CENTRE + vec2(80.0, 40.0));
    harness.step();
    harness.hover_at(PREVIEW_CENTRE);
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, -150.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    });
    for _ in 0..30 {
        harness.step(); // smooth scrolling arrives over several frames
    }
    let nudge = harness.state().nudge;
    assert!(
        nudge.x > 0.03 && nudge.y > 0.01,
        "drag didn't move: {nudge:?}"
    );
    assert!(nudge.zoom < 0.95, "scroll didn't shrink: {nudge:?}");
    assert!(
        harness.state().notes.contains(&Note::EdgeShows),
        "shrinking should reveal the photo's bottom edge"
    );
    shot(&mut harness, "3-nudged");

    // Circle preset with a transparent background.
    harness.get_by_label("Preset").click();
    harness.run_steps(4);
    harness.get_by_label("Navy circle").click();
    harness.run_steps(4);
    harness.get_by_label("Transparent background").click();
    harness.run_steps(4);
    assert!(harness.state().transparent);
    shot(&mut harness, "4-circle-transparent");

    // Export: everything after the save dialog.
    let target = out.join("export.png");
    let _ = std::fs::remove_file(&target);
    let ctx = harness.ctx.clone();
    harness.state_mut().export_to(&ctx, target.clone());
    wait_until(&mut harness, "the export", Duration::from_secs(30), |s| {
        s.export_result.is_some()
    });
    assert!(matches!(&harness.state().export_result, Some(Ok(path)) if path == &target));
    let exported = image_size(&target);
    assert_eq!(exported, (800, 800), "Navy circle is 800x800");
    shot(&mut harness, "5-exported");
}

fn image_size(path: &Path) -> (u32, u32) {
    let bytes = std::fs::read(path).unwrap();
    // PNG: width and height are big-endian u32s at bytes 16..24.
    let read = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (read(16), read(20))
}
