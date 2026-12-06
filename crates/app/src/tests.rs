//! UI tests that drive the real `Studio` through egui's test harness: clicks, drags and
//! scrolls go through the same input path as the mouse.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Vec2, accesskit::Role, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::*;
use headshot_core::{Cast, EVEN_OUT_LIMIT};

const WINDOW: Vec2 = vec2(1280.0, 800.0);
/// Middle of the preview area, between the photo list (`LEFT_WIDTH`) and the This photo
/// panel (`RIGHT_WIDTH`).
const PREVIEW_CENTRE: Pos2 = pos2(
    LEFT_WIDTH + (WINDOW.x - LEFT_WIDTH - RIGHT_WIDTH) / 2.0,
    WINDOW.y / 2.0,
);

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
    studio_at_scale(dir, 1.0)
}

/// As `studio_without_model`, on a screen with `pixels_per_point` (2.0 for Retina).
fn studio_at_scale(dir: &Path, pixels_per_point: f32) -> Harness<'static, Studio> {
    let dir = dir.to_owned();
    Harness::builder()
        .with_size(WINDOW)
        .with_pixels_per_point(pixels_per_point)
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
    // In the list, and named at the top of the This photo panel.
    harness.get_by_role_and_label(Role::Button, "broken.jpg");
    harness.get_by_role_and_label(Role::Label, "broken.jpg");
    harness.get_by_label_contains("Failed:");
    harness.get_by_label("There's nothing to adjust: the photo couldn't be read.");
    harness.get_by_label("This photo couldn't be opened.");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Adds a made-up photo of a person, already prepared, so the preview can be tested
/// without the model. Its file doesn't exist, so a full-size copy never arrives.
fn add_person(harness: &mut Harness<'_, Studio>) {
    let path = PathBuf::from(format!(
        "made-up-person-{}.jpg",
        harness.state().items.len()
    ));
    add_person_at(harness, path, false);
}

/// The made-up person: a head at (600, 450) on a 1200 x 1500 photo, with shoulders below.
/// With `blob`, a stray piece of background the model kept, at (1000, 200).
fn add_person_at(harness: &mut Harness<'_, Studio>, path: PathBuf, blob: bool) {
    let inside = |x: f32, y: f32| {
        let head = ((x - 600.0) / 200.0).powi(2) + ((y - 450.0) / 260.0).powi(2) <= 1.0;
        let body = y > 700.0 && (x - 600.0).abs() < 110.0 + (y - 700.0) * 1.5;
        let stray = blob && (x - 1000.0).powi(2) + (y - 200.0).powi(2) <= 40.0f32.powi(2);
        head || body || stray
    };
    let mask = headshot_core::Mask::from_fn(1200, 1500, |x, y| {
        image::Luma([if inside(x as f32, y as f32) { 255 } else { 0 }])
    });
    let photo = headshot_core::Photo::from_fn(1200, 1500, |x, y| {
        image::Rgb([230, 120 + (x % 50) as u8, (y % 40) as u8])
    });
    let prepared = Prepared {
        preview: Reduced::new(&photo, &mask, 1280),
        unsharpened: None,
        sharpening: worker::Sharpening::Off,
        thumb: Reduced::new(&photo, &mask, 320),
        subject: headshot_core::analyse(&mask),
        cast: None,
    };
    let studio = harness.state_mut();
    studio.items.push(Item {
        path,
        state: ItemState::Ready(Box::new(prepared)),
        nudge: Nudge::default(),
        adjust: Adjust::default(),
        notes: Vec::new(),
        thumb: None,
        thumb_dirty: true,
        touch_ups: touch_up::TouchUps::default(),
        steps: Default::default(),
        unsaved: false,
        sharpen: false,
    });
    let last = studio.items.len() - 1;
    studio.select(last);
    harness.run_steps(4);
}

fn scroll_preview(harness: &mut Harness<'_, Studio>, delta: Vec2) {
    harness.hover_at(PREVIEW_CENTRE);
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run_steps(4);
}

#[test]
fn the_preview_is_drawn_at_the_size_shown_and_says_how_big() {
    let dir = temp_dir("zoom");
    // A Retina screen: two screen pixels per point.
    let mut harness = studio_at_scale(&dir, 2.0);
    add_person(&mut harness);
    let preset = harness.state().current_preset().unwrap().clone();
    let drawn = |harness: &Harness<'_, Studio>| {
        let texture = harness
            .state()
            .preview
            .as_ref()
            .expect("a preview")
            .resolution();
        let rect = harness.state().preview_rect.expect("drawn somewhere");
        (texture, rect)
    };

    // Fitted: the whole picture is inside the panel, rendered at the size shown in
    // screen pixels, or at the preset's own size if that's smaller.
    let (texture, rect) = drawn(&harness);
    assert!(harness.state().zoom == Zoom::Fit);
    let shown = (rect.width() * 2.0).round() as usize;
    assert_eq!(texture[0], shown.min(preset.width as usize));
    harness.get_by_label_contains("Fit (");
    let fit_percent = (rect.width() * 2.0 / preset.width as f32 * 100.0).round();
    harness.get_by_label(&format!("Fit ({fit_percent}%)"));

    // 100%: one exported pixel per screen pixel, so half as many points.
    click(&mut harness, "100%");
    let (texture, rect) = drawn(&harness);
    assert_eq!(harness.state().zoom, Zoom::Scale(1.0));
    assert!((rect.width() * 2.0 - preset.width as f32).abs() < 0.5);
    assert_eq!(texture[0], preset.width as usize);

    // + and - step through the zoom levels; Cmd 0 fits again.
    click(&mut harness, "+");
    assert_eq!(harness.state().zoom, Zoom::Scale(1.5));
    click(&mut harness, "-");
    assert_eq!(harness.state().zoom, Zoom::Scale(1.0));
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num0);
    harness.run_steps(3);
    assert_eq!(harness.state().zoom, Zoom::Fit);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn zoomed_in_scrolling_looks_around_and_fitted_it_resizes_the_person() {
    let dir = temp_dir("pan");
    let mut harness = studio_at_scale(&dir, 2.0);
    add_person(&mut harness);

    // At 400% the picture is far bigger than the panel: scrolling moves the view.
    harness.state_mut().set_zoom(Zoom::Scale(4.0), Vec2::ZERO);
    harness.run_steps(3);
    harness.get_by_label_contains("Zoomed in, scroll looks around");
    let before = harness.state().preview_rect.unwrap();
    scroll_preview(&mut harness, vec2(0.0, -120.0));
    let after = harness.state().preview_rect.unwrap();
    assert!(
        after.top() < before.top() - 50.0,
        "the view should have moved"
    );
    assert_eq!(harness.state().items[0].nudge, Nudge::default());

    // Fitted, the same scroll resizes the person instead.
    harness.state_mut().set_zoom(Zoom::Fit, Vec2::ZERO);
    harness.run_steps(3);
    scroll_preview(&mut harness, vec2(0.0, -120.0));
    assert!(harness.state().items[0].nudge.zoom < 1.0);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Where a point on the full-size photo is on screen, in the preview.
fn on_screen(studio: &Studio, [x, y]: [f32; 2]) -> Pos2 {
    let rect = studio.preview_rect.expect("a preview");
    let (placement, canvas) = studio.preview_map.expect("a preview");
    let canvas_x = x * placement.scale + placement.offset_x;
    let canvas_y = y * placement.scale + placement.offset_y;
    rect.min
        + vec2(
            canvas_x / canvas.x * rect.width(),
            canvas_y / canvas.y * rect.height(),
        )
}

/// The selected photo's preview mask at a point on the full-size photo.
fn mask_at(studio: &Studio, [x, y]: [f32; 2]) -> u8 {
    let item = studio.selected_item().unwrap();
    let factor = item.prepared().unwrap().preview.factor;
    let mask = item.preview_mask().unwrap();
    mask.get_pixel((x * factor) as u32, (y * factor) as u32)[0]
}

/// Drags across the preview between two points on the full-size photo.
fn paint(harness: &mut Harness<'_, Studio>, from: [f32; 2], to: [f32; 2]) {
    let (start, end) = (
        on_screen(harness.state(), from),
        on_screen(harness.state(), to),
    );
    harness.drag_at(start);
    harness.step();
    for i in 1..=10 {
        harness.hover_at(start.lerp(end, i as f32 / 10.0));
        harness.step();
    }
    assert!(
        harness
            .state()
            .touching_up
            .as_ref()
            .unwrap()
            .stroke
            .is_some(),
        "a stroke should be under way"
    );
    harness.drop_at(end);
    harness.run_steps(3);
}

#[test]
fn painting_erases_and_restores_and_undo_brings_it_back() {
    let dir = temp_dir("paint");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    click(&mut harness, "Touch up");
    assert!(harness.state().touching_up.is_some());
    // The position controls make way for the brushes.
    assert!(harness.query_by_label("Reset position").is_none());
    let untouched = harness.state().items[0].preview_mask().unwrap().clone();

    // Erase across the forehead: gone there, the shoulders untouched.
    paint(&mut harness, [450.0, 400.0], [750.0, 400.0]);
    let state = harness.state();
    assert_eq!(state.items[0].touch_ups.edits.len(), 1);
    assert_eq!(mask_at(state, [600.0, 400.0]), 0);
    assert_eq!(mask_at(state, [600.0, 1200.0]), 255);
    assert!(
        !state.preview_is_draft,
        "redrawn in full once the stroke ends"
    );
    harness.get_by_label("Undo");

    // Restore brings part of it back.
    click(&mut harness, "Restore");
    paint(&mut harness, [600.0, 300.0], [600.0, 500.0]);
    assert_eq!(harness.state().items[0].touch_ups.edits.len(), 2);
    assert_eq!(mask_at(harness.state(), [600.0, 400.0]), 255);
    assert_eq!(mask_at(harness.state(), [480.0, 400.0]), 0);

    // Cmd Z undoes, one stroke at a time; Shift Cmd Z redoes.
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.run_steps(3);
    assert_eq!(mask_at(harness.state(), [600.0, 400.0]), 0);
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.run_steps(3);
    assert!(harness.state().items[0].touch_ups.edits.is_empty());
    assert_eq!(*harness.state().items[0].preview_mask().unwrap(), untouched);
    harness.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::Z,
    );
    harness.run_steps(3);
    assert_eq!(harness.state().items[0].touch_ups.edits.len(), 1);

    // Clear removes them all, and Undo brings them back.
    click(&mut harness, "Clear touch-ups");
    assert!(harness.state().items[0].touch_ups.edits.is_empty());
    click(&mut harness, "Undo");
    assert_eq!(harness.state().items[0].touch_ups.edits.len(), 1);

    click(&mut harness, "Done touching up");
    assert!(harness.state().touching_up.is_none());
    harness.get_by_label("1 touch-up on this photo.");
    harness.get_by_label("Reset position");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn erasing_shows_the_result_restore_shows_what_was_removed_and_option_peeks() {
    use touch_up::{CheckOn, View};
    let dir = temp_dir("views");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    let view = |harness: &Harness<'_, Studio>| harness.state().preview_view;
    assert_eq!(view(&harness), None, "outside touch-up mode");

    // Erase shows the finished picture, on the preset's own background.
    click(&mut harness, "Touch up");
    let result = View {
        ghost: false,
        check_on: CheckOn::Preset,
    };
    let ghost = View {
        ghost: true,
        ..result
    };
    assert_eq!(view(&harness), Some(result));

    // Holding Option peeks at what's been removed, and letting go goes back.
    harness.event(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
    harness.run_steps(3);
    assert_eq!(view(&harness), Some(ghost));
    harness.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    harness.run_steps(3);
    assert_eq!(view(&harness), Some(result));

    // Restore needs to see what's been removed; back to Erase, the result again.
    click(&mut harness, "Restore");
    assert_eq!(view(&harness), Some(ghost));
    click(&mut harness, "Erase");
    assert_eq!(view(&harness), Some(result));
    click(&mut harness, "Show removed parts");
    assert_eq!(view(&harness), Some(ghost));
    click(&mut harness, "Show removed parts");

    // A contrasting background, for spotting stray hair. Only the preview changes.
    click(&mut harness, "Green");
    assert_eq!(
        view(&harness),
        Some(View {
            check_on: CheckOn::Green,
            ..result
        })
    );
    click(&mut harness, "Done touching up");
    assert_eq!(view(&harness), None);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn remove_piece_takes_a_stray_blob_but_not_the_person() {
    let dir = temp_dir("piece");
    let mut harness = studio_without_model(&dir);
    add_person_at(&mut harness, PathBuf::from("made-up-blob.jpg"), true);
    click(&mut harness, "Touch up");
    click(&mut harness, "Remove piece");
    let click_on = |harness: &mut Harness<'_, Studio>, point: [f32; 2]| {
        let at = on_screen(harness.state(), point);
        harness.drag_at(at);
        harness.step();
        harness.drop_at(at);
        harness.run_steps(3);
    };

    click_on(&mut harness, [600.0, 450.0]);
    harness.get_by_label("That's part of the person. Use Erase for it.");
    assert!(harness.state().items[0].touch_ups.edits.is_empty());

    assert_eq!(mask_at(harness.state(), [1000.0, 200.0]), 255);
    click_on(&mut harness, [1010.0, 190.0]);
    assert_eq!(harness.state().items[0].touch_ups.edits.len(), 1);
    assert_eq!(mask_at(harness.state(), [1000.0, 200.0]), 0);
    assert_eq!(mask_at(harness.state(), [600.0, 450.0]), 255);
    assert!(
        harness
            .query_by_label_contains("part of the person")
            .is_none()
    );
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_photo_comes_back_where_it_was_left_and_the_last_batch_can_be_reopened() {
    let dir = temp_dir("reopen");
    let photo = dir.join("person.jpg");
    std::fs::write(&photo, b"not really a photo").unwrap();
    let mut harness = studio_without_model(&dir);
    harness.get_by_label("Add photos…");
    assert!(
        harness
            .query_by_label_contains("Reopen last photos")
            .is_none()
    );
    add_person_at(&mut harness, photo.clone(), false);
    // As adding a photo does.
    harness.state_mut().batch_unsaved = true;

    // Drag the person down; it's saved once the mouse is let go.
    harness.drag_at(PREVIEW_CENTRE);
    harness.step();
    for i in 1..=5 {
        harness.hover_at(PREVIEW_CENTRE + vec2(0.0, i as f32 * 10.0));
        harness.step();
    }
    harness.drop_at(PREVIEW_CENTRE + vec2(0.0, 50.0));
    harness.run_steps(3);
    let nudge = harness.state().items[0].nudge;
    assert!(nudge.y > 0.02, "{nudge:?}");
    assert!(!harness.state().items[0].unsaved);
    drop(harness);

    // Next time, the window offers the photos again, each where it was left.
    let mut harness = studio_without_model(&dir);
    click(&mut harness, "Reopen last photos (1)");
    assert_eq!(harness.state().items.len(), 1);
    assert_eq!(harness.state().items[0].path, photo);
    assert_eq!(harness.state().items[0].nudge, nudge);
    assert!(
        harness
            .query_by_label_contains("Reopen last photos")
            .is_none()
    );
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn edge_settings_can_be_given_to_every_photo_and_reset() {
    let dir = temp_dir("edge");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    add_person(&mut harness);
    let tight = Adjust {
        tighten: 0.6,
        soften: 0.3,
        brightness: 0.2,
        warmth: 0.0,
    };
    // Only the edge is shared or reset here; the brightness stays with its photo.
    let edge_only = Adjust {
        brightness: 0.0,
        ..tight
    };
    let colour_only = Adjust {
        tighten: 0.0,
        soften: 0.0,
        ..tight
    };
    harness.state_mut().set_adjust(tight);
    harness.run_steps(3);
    let adjusts =
        |h: &Harness<'_, Studio>| h.state().items.iter().map(|i| i.adjust).collect::<Vec<_>>();
    assert_eq!(adjusts(&harness), [Adjust::default(), tight]);
    // The made-up person has framing notes, and "Check this one" comes first in the list.
    // With nothing to check, the adjusted photo says so and the other is just ready.
    for item in &mut harness.state_mut().items {
        item.notes.clear();
    }
    harness.run_steps(2);
    harness.get_by_label("Edge, colour");
    harness.get_by_label("Ready");

    // The edge controls are open and in view, without scrolling.
    let window = Rect::from_min_size(Pos2::ZERO, WINDOW);
    let slider = harness.get_by_role_and_label(Role::Slider, "Tighten edge");
    assert!(window.contains_rect(slider.rect()), "{:?}", slider.rect());

    // Copy only the edge to the other photo.
    click(&mut harness, "Copy to other photos…");
    click(&mut harness, "Brightness (+0.20 stops)");
    click(&mut harness, "Copy to 1 photo");
    assert_eq!(adjusts(&harness), [edge_only, tight]);
    harness.get_by_label("Copied edge to 1 photo.");
    click(&mut harness, "Reset edge");
    assert_eq!(adjusts(&harness), [edge_only, colour_only]);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn warmth_is_evened_out_from_the_measured_casts_and_brightness_shared_by_hand() {
    let dir = temp_dir("colour");
    let mut harness = studio_without_model(&dir);
    for _ in 0..3 {
        add_person(&mut harness);
    }
    // As the worker would have measured them: one warm, one cool, and one in colours
    // with nothing white or grey to go by.
    let casts = [Some(Cast(0.2)), Some(Cast(-0.2)), None];
    for (item, cast) in harness.state_mut().items.iter_mut().zip(casts) {
        let ItemState::Ready(prepared) = &mut item.state else {
            unreachable!("the made-up people are ready");
        };
        prepared.cast = cast;
    }
    let adjusts =
        |h: &Harness<'_, Studio>| h.state().items.iter().map(|i| i.adjust).collect::<Vec<_>>();
    harness.state_mut().set_adjust(Adjust {
        tighten: 0.5,
        brightness: 0.3,
        ..Adjust::default()
    });
    harness.run_steps(3);

    // Evening out works across every photo, so it's under the list of all of them.
    let button = harness.get_by_label("Even out warmth").rect();
    assert!(button.right() < LEFT_WIDTH, "{button:?}");
    click(&mut harness, "Even out warmth");
    let after = adjusts(&harness);
    assert!(after[0].warmth < 0.0, "the warm photo is cooled: {after:?}");
    assert!(after[1].warmth > 0.0, "the cool photo is warmed: {after:?}");
    assert_eq!(after[2].warmth, 0.0, "nothing to measure, so left alone");
    assert!(after.iter().all(|a| a.warmth.abs() <= EVEN_OUT_LIMIT));
    let note = harness.state().warmth_note.clone().unwrap();
    assert!(note.contains("made-up-person-2.jpg"), "{note}");
    harness.get_by_label(note.as_str());
    // Evening out never touches brightness.
    assert_eq!(after[2].brightness, 0.3);
    assert_eq!(after[0].brightness, 0.0);

    // Copy just the brightness to the others.
    click(&mut harness, "Copy to other photos…");
    click(&mut harness, "Edge (tighten 0.50, soften 0.00)");
    click(&mut harness, "Copy to 2 photos");
    assert!(adjusts(&harness).iter().all(|a| a.brightness == 0.3));
    assert_eq!(adjusts(&harness)[0].warmth, after[0].warmth, "warmth kept");
    assert_eq!(adjusts(&harness)[0].tighten, 0.0, "the edge wasn't ticked");

    click(&mut harness, "Reset colour");
    let selected = adjusts(&harness)[2];
    assert_eq!(
        selected,
        Adjust {
            tighten: 0.5,
            ..Adjust::default()
        },
        "the edge is kept"
    );
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn undo(harness: &mut Harness<'_, Studio>) {
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.run_steps(3);
}

fn redo(harness: &mut Harness<'_, Studio>) {
    harness.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::Z,
    );
    harness.run_steps(3);
}

#[test]
fn a_drag_a_slider_and_a_burst_of_scrolling_each_undo_in_one_step() {
    let dir = temp_dir("undo-placing");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    harness.run_steps(3);
    let placing = |h: &Harness<'_, Studio>| (h.state().items[0].nudge, h.state().items[0].adjust);
    let start = placing(&harness);
    assert_eq!(start, (Nudge::default(), Adjust::default()));

    // A drag across many frames.
    harness.drag_at(PREVIEW_CENTRE);
    harness.step();
    for i in 1..=10 {
        harness.hover_at(PREVIEW_CENTRE + vec2(0.0, 6.0 * i as f32));
        harness.step();
    }
    harness.drop_at(PREVIEW_CENTRE + vec2(0.0, 60.0));
    harness.run_steps(3);
    let dragged = placing(&harness);
    assert!(dragged.0.y > 0.02, "{dragged:?}");

    // A burst of scrolling, a frame apart.
    harness.hover_at(PREVIEW_CENTRE);
    for _ in 0..5 {
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 30.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
        harness.step();
    }
    harness.run_steps(4);
    let scrolled = placing(&harness);
    assert!(scrolled.0.zoom > dragged.0.zoom + 0.05, "{scrolled:?}");

    // A slider dragged along.
    let slider = harness
        .get_by_role_and_label(Role::Slider, "Tighten edge")
        .rect();
    let (from, to) = (slider.left_center() + vec2(4.0, 0.0), slider.center());
    harness.drag_at(from);
    harness.step();
    for i in 1..=8 {
        harness.hover_at(from.lerp(to, i as f32 / 8.0));
        harness.step();
    }
    harness.drop_at(to);
    harness.run_steps(3);
    let tightened = placing(&harness);
    assert!(tightened.1.tighten > 0.1, "{tightened:?}");
    assert_eq!(tightened.0, scrolled.0);

    // Back one gesture at a time, then forward again.
    undo(&mut harness);
    assert_eq!(placing(&harness), scrolled);
    undo(&mut harness);
    assert_eq!(placing(&harness), dragged);
    undo(&mut harness);
    assert_eq!(placing(&harness), start);
    undo(&mut harness);
    assert_eq!(placing(&harness), start, "nothing further back");
    redo(&mut harness);
    assert_eq!(placing(&harness), dragged);
    redo(&mut harness);
    assert_eq!(placing(&harness), scrolled);

    // A new change after undoing starts afresh: there's nothing left to redo.
    harness.state_mut().set_nudge(Nudge::default());
    harness.run_steps(3);
    redo(&mut harness);
    assert_eq!(placing(&harness).0, Nudge::default());
    undo(&mut harness);
    assert_eq!(placing(&harness), scrolled);

    // The Undo and Redo buttons at the top of the panel do the same.
    click(&mut harness, "Undo");
    assert_eq!(placing(&harness), dragged);
    click(&mut harness, "Redo");
    assert_eq!(placing(&harness), scrolled);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_list_says_which_photos_are_adjusted_and_touched_up() {
    let dir = temp_dir("list-marks");
    let mut harness = studio_without_model(&dir);
    for _ in 0..5 {
        add_person(&mut harness);
    }
    {
        let items = &mut harness.state_mut().items;
        let piece = headshot_core::Edit::RemovePiece { x: 1.0, y: 1.0 };
        items[1].nudge.y = 0.1;
        items[2].touch_ups.edits.push(piece.clone());
        items[3].adjust.warmth = 0.2;
        items[3].touch_ups.edits.push(piece);
        items[4].nudge.zoom = 1.2;
        items[4].adjust.soften = 0.3;
        for item in items.iter_mut() {
            item.thumb_dirty = false;
            item.notes.clear(); // nothing to check, so the marks show
        }
    }
    harness.run_steps(2);
    for label in [
        "Ready",
        "Moved",
        "Touched up",
        "Colour, touched up",
        "Moved, edge",
    ] {
        harness.get_by_label(label);
    }
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn sharpen_face_is_offered_only_with_its_model_and_is_kept_with_the_photo() {
    let dir = temp_dir("sharpen");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);

    harness.state_mut().sharpen_model = false;
    harness.run_steps(2);
    harness.get_by_label("Needs the face sharpening model, which isn't installed.");
    harness.get_by_label("Sharpen face").click();
    harness.run_steps(2);
    assert!(
        !harness.state().items[0].sharpen,
        "greyed out without the model"
    );

    harness.state_mut().sharpen_model = true;
    harness.run_steps(2);
    harness.get_by_label("Sharpen face").click();
    harness.run_steps(1);
    let item = &harness.state().items[0];
    assert!(item.sharpen);
    assert!(
        item.settings().sharpen_face,
        "saved with the photo's settings"
    );
    assert!(
        item.ready_status().contains("harpened"),
        "{}",
        item.ready_status()
    );
}

#[test]
fn sharpen_face_is_one_undo_step_among_the_others() {
    let dir = temp_dir("sharpen-undo");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    harness.state_mut().sharpen_model = true;
    let moved = Nudge {
        x: 0.1,
        ..Nudge::default()
    };
    harness.state_mut().set_nudge(moved);
    // Long enough, with the mouse up, for the move to be a step of its own.
    harness.run_steps(40);
    harness.get_by_label("Sharpen face").click();
    harness.run_steps(40);
    let state = |h: &Harness<'_, Studio>| (h.state().items[0].nudge, h.state().items[0].sharpen);
    assert_eq!(state(&harness), (moved, true));

    undo(&mut harness);
    assert_eq!(
        state(&harness),
        (moved, false),
        "the tick undone, the move kept"
    );
    undo(&mut harness);
    assert_eq!(state(&harness), (Nudge::default(), false));
    redo(&mut harness);
    redo(&mut harness);
    assert_eq!(state(&harness), (moved, true));
    // Saved as it now is.
    assert!(harness.state().items[0].settings().sharpen_face);
}

#[test]
fn hold_to_see_before_shows_the_photo_unsharpened_only_while_held() {
    let dir = temp_dir("compare");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    {
        let studio = harness.state_mut();
        studio.sharpen_model = true;
        let item = &mut studio.items[0];
        item.sharpen = true;
        let ItemState::Ready(prepared) = &mut item.state else {
            panic!("the made-up person is ready");
        };
        prepared.unsharpened = Some(prepared.preview.clone());
        prepared.sharpening = worker::Sharpening::Done;
    }
    harness.run_steps(2);
    assert!(!harness.state().comparing);

    let button = harness.get_by_label("Hold to see before").rect().center();
    harness.hover_at(button);
    harness.drag_at(button);
    harness.run_steps(2);
    assert!(harness.state().comparing, "held");
    harness.drop_at(button);
    harness.run_steps(2);
    assert!(!harness.state().comparing, "let go");
}

#[test]
fn a_photo_that_cant_be_sharpened_says_why() {
    let dir = temp_dir("not-sharpened");
    let mut harness = studio_without_model(&dir);
    add_person(&mut harness);
    {
        let studio = harness.state_mut();
        studio.sharpen_model = true;
        let item = &mut studio.items[0];
        item.sharpen = true;
        let ItemState::Ready(prepared) = &mut item.state else {
            panic!("the made-up person is ready");
        };
        prepared.sharpening =
            worker::Sharpening::NotDone("The face is big enough to be sharp already.".into());
    }
    harness.run_steps(2);
    harness.get_by_label("The face is big enough to be sharp already.");
    assert!(harness.query_by_label("Hold to see before").is_none());
}

#[test]
fn copy_to_other_photos_copies_whats_ticked_and_can_skip_photos_with_their_own() {
    let dir = temp_dir("copy");
    let mut harness = studio_without_model(&dir);
    for _ in 0..3 {
        add_person(&mut harness);
    }
    let own = Adjust {
        soften: 0.4,
        warmth: -0.2,
        ..Adjust::default()
    };
    let from = Adjust {
        tighten: 0.7,
        soften: 0.1,
        brightness: 0.25,
        warmth: 0.3,
    };
    {
        let items = &mut harness.state_mut().items;
        items[1].adjust = own; // its own edge and warmth
        items[2].adjust = from; // the selected photo
        items[0].nudge.x = 0.1; // a position, which never travels
    }
    harness.run_steps(2);
    let adjusts =
        |h: &Harness<'_, Studio>| h.state().items.iter().map(|i| i.adjust).collect::<Vec<_>>();

    // Everything, skipping settings a photo already has.
    harness.state_mut().copy_choice = inspector::CopyChoice {
        edge: true,
        brightness: true,
        warmth: true,
        skip_set: true,
    };
    click(&mut harness, "Copy to other photos…");
    click(&mut harness, "Copy to 2 photos");
    let after = adjusts(&harness);
    assert_eq!(after[0], from, "nothing of its own, so it takes everything");
    assert_eq!(
        after[1],
        Adjust {
            brightness: from.brightness,
            ..own
        },
        "keeps its own edge and warmth, takes the brightness"
    );
    assert_eq!(harness.state().items[0].nudge.x, 0.1, "position stays");
    harness.get_by_label("Copied edge, brightness and warmth to 2 photos.");

    // Again: nothing left to change, so the button is greyed out.
    click(&mut harness, "Copy to other photos…");
    harness.get_by_label("Nothing would change.");
    harness.get_by_label("Copy");
    assert_eq!(harness.state().copy_targets(harness.state().copy_choice), 0);
    // Without skipping, the second photo would be changed too.
    click(&mut harness, "Skip photos that have their own");
    click(&mut harness, "Copy to 1 photo");
    assert_eq!(adjusts(&harness)[1], from);

    // Each photo changed is one undo step of its own.
    harness.state_mut().select(1);
    harness.run_steps(2);
    undo(&mut harness);
    assert_eq!(
        adjusts(&harness)[1],
        Adjust {
            brightness: from.brightness,
            ..own
        }
    );
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn touch_ups_are_saved_and_come_back_with_the_photo() {
    let dir = temp_dir("keep-touch-ups");
    // A real file, so the photo can be recognised again; the worker can't open it, which
    // doesn't matter here.
    let photo = dir.join("person.jpg");
    std::fs::write(&photo, b"not really a photo").unwrap();
    let mut harness = studio_without_model(&dir);
    add_person_at(&mut harness, photo.clone(), false);
    click(&mut harness, "Touch up");
    paint(&mut harness, [450.0, 400.0], [750.0, 400.0]);
    click(&mut harness, "Done touching up");
    let edits = harness.state().items[0].touch_ups.edits.clone();
    assert_eq!(edits.len(), 1);
    drop(harness);

    // Next time the app opens, adding the photo brings its touch-ups with it.
    let mut harness = studio_without_model(&dir);
    harness.state_mut().add(vec![photo]);
    assert_eq!(harness.state().items[0].touch_ups.edits, edits);
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Clicks the button (or radio button) with this text, then lets the UI settle.
fn click(harness: &mut Harness<'_, Studio>, text: &str) {
    // Scrolled into view first, as a person would: a click lands where the control is on
    // screen, and the panels scroll.
    // Scrolling is animated, so wait until the control has stopped moving.
    harness.get_by_label(text).scroll_to_me();
    let mut at = harness.get_by_label(text).rect();
    for _ in 0..30 {
        harness.step();
        let now = harness.get_by_label(text).rect();
        if now == at {
            break;
        }
        at = now;
    }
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

    click(&mut harness, "Manage presets…");
    click(&mut harness, "Edit");
    assert!(harness.state().editor.is_some());
    harness.get_by_label("Edit preset");
    // Until it's saved or cancelled: the window stays open, and nothing exports.
    assert!(harness.query_by_label("Close").is_none());
    assert!(!harness.state().can_export());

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
    click(&mut harness, "Close");
    assert!(!harness.state().presets_open);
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

    click(&mut harness, "Manage presets…");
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

    click(&mut harness, "Manage presets…");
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

    click(&mut harness, "Manage presets…");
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
    click(&mut harness, "Manage presets…");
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
    retype(&mut harness, "File names", "{photo} {preset} {size}");
    // Sizes are tick boxes in the same window, showing their width and height.
    harness.get_by_label("1000 x 1000 (the preset's size)");
    click(&mut harness, "2000 x 2000");
    click(&mut harness, "400 x 400");
    click(&mut harness, "Done");
    assert!(!harness.state().options_open);
    // The Export section says what will be written.
    harness.get_by_label("JPEG at quality 90, 2 presets, 3 sizes, a folder per preset");
    harness.get_by_label("Sizes: 1000 x 1000, 2000 x 2000, 400 x 400");
    let chosen = harness.state().settings.clone();
    assert_eq!(chosen.format, Format::Jpeg);
    assert_eq!(chosen.extra_sizes, [2000, 400]);
    assert_eq!(chosen.also_presets, ["Sunrise"]);
    drop(harness);

    // A new session starts with the same choices.
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    assert_eq!(harness.state().settings, chosen);
    harness.get_by_label("JPEG at quality 90, 2 presets, 3 sizes, a folder per preset");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn smallest_png_is_offered_for_png_and_remembered() {
    let dir = temp_dir("png-size");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    click(&mut harness, "Export options…");
    click(&mut harness, "Smallest file");
    click(&mut harness, "Done");
    harness.get_by_label("PNG in 256 colours, this preset");
    assert_eq!(harness.state().settings.png_size, PngSize::Smallest);
    harness.state_mut().save_settings();
    drop(harness);

    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    assert_eq!(harness.state().settings.png_size, PngSize::Smallest);
    // JPEG has its own quality instead.
    click(&mut harness, "Export options…");
    click(&mut harness, "JPEG");
    assert!(harness.query_by_label("Smallest file").is_none());
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn other_sizes_are_checked_before_they_are_added() {
    let dir = temp_dir("other-sizes");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    click(&mut harness, "Export options…");

    // Not a number, or too small: refused with the reason, and nothing added.
    retype(&mut harness, "Other size", "big");
    click(&mut harness, "Add");
    harness.get_by_label("'big' isn't a whole number of pixels.");
    retype(&mut harness, "Other size", "5");
    click(&mut harness, "Add");
    harness.get_by_label_contains("Sizes must be from 16");
    assert!(harness.state().settings.extra_sizes.is_empty());

    // A good one joins the list, ticked, and the field empties for the next.
    retype(&mut harness, "Other size", "512");
    click(&mut harness, "Add");
    assert_eq!(harness.state().settings.extra_sizes, [512]);
    assert!(harness.state().sizes_error.is_none());
    assert!(harness.state().sizes_text.is_empty());
    harness.get_by_label("512 x 512");
    harness.get_by_label("PNG, this preset, 2 sizes");

    // A portrait preset shows each size's real shape.
    harness.state_mut().settings.extra_sizes = vec![300];
    let library = harness.state_mut().library.as_mut().unwrap();
    library.presets[0].width = 800;
    library.presets[0].height = 1000;
    harness.run_steps(3);
    harness.get_by_label("240 x 300");
    harness.get_by_label("800 x 1000 (the preset's size)");
    drop(harness);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_file_names_stop_export_and_say_why() {
    let dir = temp_dir("export-problems");
    let mut harness = studio_without_model(&dir);
    harness.run_steps(2);
    click(&mut harness, "Export options…");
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
    click(&mut harness, "Manage presets…");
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
        // A Retina screen, as on the MacBooks it's used on.
        .with_pixels_per_point(2.0)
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

    // Once still, the preview is drawn from the full-size photo, at real size on screen.
    let selected = harness.state().items[1].path.clone();
    wait_until(
        &mut harness,
        "the full-size copy",
        Duration::from_secs(20),
        |s| s.detail.as_ref().is_some_and(|(path, _)| *path == selected),
    );
    harness.run_steps(3);
    shot(&mut harness, "1b-fitted-full-detail");
    click(&mut harness, "200%");
    // Look at the hair at the top of the head: pan so the picture's top is in view.
    harness.state_mut().pan.y = 10_000.0;
    harness.run_steps(4);
    shot(&mut harness, "1c-zoomed-200");
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num0);
    harness.run_steps(3);
    assert_eq!(harness.state().zoom, Zoom::Fit);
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

    // Even out warmth across the batch, measured on the white and grey parts of each
    // person. Every photo is either evened out or named as left alone.
    click(&mut harness, "Even out warmth");
    let note = harness.state().warmth_note.clone().unwrap();
    println!("{note}");
    for item in &harness.state().items {
        let cast = match &item.state {
            ItemState::Ready(prepared) => prepared.cast,
            _ => None,
        };
        println!(
            "  {}: cast {cast:?}, warmth {:.3}",
            file_name(&item.path),
            item.adjust.warmth
        );
        assert!(item.adjust.warmth.abs() <= EVEN_OUT_LIMIT);
    }
    assert!(
        note.starts_with("Evened out") || note.starts_with("Nothing"),
        "{note}"
    );
    wait_until(
        &mut harness,
        "thumbnails to redraw",
        Duration::from_secs(10),
        |s| s.items.iter().all(|i| !i.thumb_dirty),
    );
    shot(&mut harness, "2a-warmth-evened");
    click(&mut harness, "Copy to other photos…");
    shot(&mut harness, "2b-copy-to-other-photos");
    click(&mut harness, "Cancel");
    assert!(!harness.state().copy_open);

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

    // Touch up the selected photo: erase across its left shoulder. The removed part shows
    // tinted while touching up, and only this photo's file changes.
    let touched = harness.state().selected.unwrap();
    click(&mut harness, "Touch up");
    let rect = harness.state().preview_rect.unwrap();
    let (start, end) = (
        rect.lerp_inside(vec2(0.15, 0.8)),
        rect.lerp_inside(vec2(0.4, 0.8)),
    );
    harness.drag_at(start);
    harness.step();
    for i in 1..=10 {
        harness.hover_at(start.lerp(end, i as f32 / 10.0));
        harness.step();
    }
    harness.drop_at(end);
    harness.run_steps(3);
    assert_eq!(harness.state().items[touched].touch_ups.edits.len(), 1);
    // Erase shows the result; Restore shows what was removed as a faint ghost; and the
    // cut-out can be checked on a contrasting background.
    shot(&mut harness, "3a-touching-up");
    click(&mut harness, "Restore");
    shot(&mut harness, "3a1-restore-ghost");
    click(&mut harness, "Erase");
    click(&mut harness, "Green");
    shot(&mut harness, "3a1b-check-on-green");
    click(&mut harness, "Preset's");
    click(&mut harness, "Done touching up");
    harness.run_steps(3);
    shot(&mut harness, "3a2-touched-up");
    let again = out.join("exported-touched");
    let _ = std::fs::remove_dir_all(&again);
    std::fs::create_dir_all(&again).unwrap();
    harness.state_mut().export_all_to(&again);
    wait_until(
        &mut harness,
        "the export with touch-ups",
        Duration::from_secs(10 * count as u64),
        |s| matches!(s.export, ExportState::Finished { .. }),
    );
    let stem = harness.state().items[touched]
        .path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut changed = Vec::new();
    for entry in std::fs::read_dir(&exported).unwrap() {
        let before = entry.unwrap().path();
        let after = again.join(before.file_name().unwrap());
        if std::fs::read(&before).unwrap() != std::fs::read(&after).unwrap() {
            changed.push(file_name(&before));
        }
    }
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert!(changed[0].starts_with(&stem), "{changed:?} for {stem}");

    // Sharpen the smallest face, if the sharpening model is installed: the preview and its
    // full-size copy come from the sharpened photo, "Hold to see before" shows it as it
    // was, and export changes only that photo's file.
    if harness.state().sharpen_model {
        let smallest = harness
            .state()
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| Some((i, item.prepared()?.subject.as_ref()?.face?)))
            .min_by(|(_, a), (_, b)| a.eye_to_mouth.total_cmp(&b.eye_to_mouth))
            .map(|(i, _)| i)
            .expect("a face in one of the photos");
        harness.state_mut().select(smallest);
        harness.run_steps(3);
        click(&mut harness, "Sharpen face");
        let sharpening = |s: &Studio| s.items[smallest].prepared().map(|p| p.sharpening.clone());
        wait_until(&mut harness, "sharpening", Duration::from_secs(60), |s| {
            sharpening(s).is_some_and(|done| done != worker::Sharpening::Off)
        });
        let done = sharpening(harness.state());
        if done == Some(worker::Sharpening::Done) {
            wait_until(
                &mut harness,
                "the sharpened full-size copy",
                Duration::from_secs(60),
                |s| s.detail.as_ref().is_some_and(|(_, copy)| copy.factor > 1.0),
            );
            shot(&mut harness, "3a3-sharpened");
            harness.get_by_label("Hold to see before").scroll_to_me();
            harness.run_steps(10);
            let button = harness.get_by_label("Hold to see before").rect().center();
            harness.hover_at(button);
            harness.drag_at(button);
            harness.run_steps(3);
            assert!(harness.state().comparing);
            shot(&mut harness, "3a4-before-sharpening");
            harness.drop_at(button);
            harness.run_steps(3);

            let sharpened = out.join("exported-sharpened");
            let _ = std::fs::remove_dir_all(&sharpened);
            std::fs::create_dir_all(&sharpened).unwrap();
            harness.state_mut().export_all_to(&sharpened);
            wait_until(
                &mut harness,
                "the export with a sharpened face",
                Duration::from_secs(10 * count as u64),
                |s| matches!(s.export, ExportState::Finished { .. }),
            );
            let stem = harness.state().items[smallest]
                .path
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut changed = Vec::new();
            for entry in std::fs::read_dir(&again).unwrap() {
                let before = entry.unwrap().path();
                let after = sharpened.join(before.file_name().unwrap());
                if std::fs::read(&before).unwrap() != std::fs::read(&after).unwrap() {
                    changed.push(file_name(&before));
                }
            }
            assert_eq!(changed.len(), 1, "{changed:?}");
            assert!(changed[0].starts_with(&stem), "{changed:?} for {stem}");
        } else {
            println!("the smallest face wasn't sharpened: {done:?}");
        }
        // Back as it was, for the rest of the session.
        click(&mut harness, "Sharpen face");
        wait_until(&mut harness, "unsharpening", Duration::from_secs(60), |s| {
            sharpening(s) == Some(worker::Sharpening::Off)
        });
    }

    // Again as JPEG, with a second preset and an extra size, a folder per preset.
    click(&mut harness, "Export options…");
    click(&mut harness, "JPEG");
    click(&mut harness, "Navy circle");
    click(&mut harness, "A folder for each preset");
    click(&mut harness, "300 x 300");
    shot(&mut harness, "3b-export-options");
    click(&mut harness, "Done");
    // Two presets, two sizes each, for every photo.
    harness.get_by_label_contains(&format!("({} files)", exportable * 4));
    shot(&mut harness, "3b2-sizes-ticked");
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
    click(&mut harness, "Manage presets…");
    click(&mut harness, "Edit");
    click(&mut harness, "Gradient");
    click(&mut harness, "Circle");
    harness.run_steps(4);
    assert!(!harness.state().preview_dirty);
    shot(&mut harness, "4-editing");
    assert!(
        harness.query_by_label("Close").is_none(),
        "Save or Cancel first"
    );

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
    click(&mut harness, "Close");

    // The smallest window the app allows: the buttons that act stay in view, and the
    // photo's sections scroll.
    harness.set_size(vec2(900.0, 560.0));
    harness.run_steps(6);
    shot(&mut harness, "6b-smallest-window");
    let window = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 560.0));
    for label in [
        "Copy to other photos…",
        "Export this photo…",
        "Even out warmth",
    ] {
        let rect = harness.get_by_label(label).rect();
        assert!(window.contains_rect(rect), "{label} at {rect:?}");
    }
    let rect = harness.get_by_label_contains("Export all (").rect();
    assert!(window.contains_rect(rect), "Export all at {rect:?}");
    click(&mut harness, "Reset colour");
    shot(&mut harness, "6c-smallest-window-scrolled");
    harness.set_size(WINDOW);
    harness.run_steps(6);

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
