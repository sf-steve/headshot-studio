//! Milestone 19: degrades sharp photos to the quality of the poor test photo, restores
//! them, and compares the results with the sharp original, so faithfulness is judged
//! against the real person rather than by eye.
//!
//!     cargo run --release -p headshot-cli --example restore_degraded -- [--faces-only] <out-dir> <photos...>
//!
//! For each photo it writes, into `<out-dir>/<name>/`:
//! - `face-*.png`: 512 x 512 faces lined up the same way: the sharp original, the degraded
//!   input, GFPGAN, GFPGAN kept to the original's shape at radius 2 and 4, CodeFormer 0.8.
//! - `whole-*.png`: the photo enlarged: the sharp original, plain enlarging, and GFPGAN
//!   (radius 2) pasted into plain enlarging and into Real-ESRGAN.
//!
//! and prints each face's shape error against the original's (lower is closer).
//! Needs the models from scripts/fetch-model.sh and scripts/fetch-restore-models.sh.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, bail};
use headshot_core::{
    Face, FaceDetector, FaceRestorer, Photo, Upscaler, align, default_face_model_path, keep_shape,
    load, paste_back, scale_for,
};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};

/// The poor test photo's eye distance, in pixels.
const SMALL_EYES: f32 = 77.0;
/// The poor test photo's size.
const CROP: u32 = 400;
/// A slight blur before compressing; the test photo is softer than its size alone explains.
const SOFTEN: f32 = 0.8;
const JPEG_QUALITY: u8 = 85;

fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let faces_only = args.first().is_some_and(|a| a == "--faces-only");
    if faces_only {
        args.remove(0);
    }
    let Some((out_dir, photos)) = args.split_first() else {
        bail!("usage: restore_degraded [--faces-only] <out-dir> <photos...>");
    };
    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/restore");
    let mut detector = FaceDetector::new(&default_face_model_path())?;
    let mut gfpgan = FaceRestorer::new(&models.join("gfpgan_1.4.onnx"))?;
    let mut codeformer = FaceRestorer::new(&models.join("codeformer.onnx"))?;
    let mut upscaler = Upscaler::new(&models.join("real_esrgan_x4_fp16.onnx"))?;

    println!("Each face against the sharp original: shape error (lower is closer) / detail");
    println!("match (-1 to 1; higher means the fine detail is the person's real detail) /");
    println!("detail error (lower is closer).");
    println!(
        "{:<12} {:>5}  {:>16} {:>16} {:>16} {:>16} {:>16}",
        "photo", "jpeg", "degraded", "gfpgan", "keep 2", "keep 4", "codeformer"
    );
    for photo_path in photos {
        let path = Path::new(photo_path);
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let out = PathBuf::from(out_dir).join(name.as_ref());
        std::fs::create_dir_all(&out)?;

        let sharp = load(path)?;
        let face = best_face(&mut detector, &sharp).context("no face in the sharp photo")?;

        // Degrade: shrink to the test photo's face size, crop, soften, compress.
        let shrink = SMALL_EYES / face.eye_distance();
        let (sw, sh) = (
            (sharp.width() as f32 * shrink).round() as u32,
            (sharp.height() as f32 * shrink).round() as u32,
        );
        if sw < CROP || sh < CROP {
            println!("{name}: too small to crop {CROP} x {CROP} at the test photo's face size");
            continue;
        }
        let small = imageops::resize(&sharp, sw, sh, FilterType::Triangle);
        let [cx, cy] = face.centre().map(|v| v * shrink);
        let x0 = (cx - CROP as f32 / 2.0).clamp(0.0, (sw - CROP) as f32) as u32;
        let y0 = (cy - 0.45 * CROP as f32).clamp(0.0, (sh - CROP) as f32) as u32;
        let cropped = imageops::crop_imm(&small, x0, y0, CROP, CROP).to_image();
        let soft = imageops::blur(&cropped, SOFTEN);
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY).encode_image(&soft)?;
        std::fs::write(out.join("degraded.jpg"), &jpeg)?;
        let degraded = image::load(Cursor::new(&jpeg), image::ImageFormat::Jpeg)?.to_rgb8();

        // The faces, all lined up by the points found in the degraded photo; for the
        // original, those points mapped back onto the sharp photo, so every face is lined
        // up exactly the same way.
        let found = best_face(&mut detector, &degraded).context("no face once degraded")?;
        let (input, to_face) = align(&degraded, &found);
        let mapped = Face {
            points: found
                .points
                .map(|[x, y]| [(x + x0 as f32) / shrink, (y + y0 as f32) / shrink]),
            ..found.clone()
        };
        let truth = align(&sharp, &mapped).0;
        let started = Instant::now();
        let restored = gfpgan.restore(&input, 0.0)?;
        let gfpgan_time = started.elapsed().as_secs_f32();
        let keep2 = keep_shape(&input, &restored, 2.0);
        let keep4 = keep_shape(&input, &restored, 4.0);
        let code = codeformer.restore(&input, 0.8)?;
        for (file, face) in [
            ("face-0-original", &truth),
            ("face-1-degraded", &input),
            ("face-2-gfpgan", &restored),
            ("face-3-keep-2", &keep2),
            ("face-4-keep-4", &keep4),
            ("face-5-codeformer-0.8", &code),
        ] {
            face.save(out.join(format!("{file}.png")))?;
        }
        let score = |face: &Photo| {
            let (matched, error) = detail_match(face, &truth);
            format!(
                "{:.1} / {matched:.2} / {error:.1}",
                shape_error(face, &truth)
            )
        };
        println!(
            "{name:<12} {:>4}K  {:>16} {:>16} {:>16} {:>16} {:>16}   (gfpgan {gfpgan_time:.1}s)",
            jpeg.len() / 1024,
            score(&input),
            score(&restored),
            score(&keep2),
            score(&keep4),
            score(&code),
        );

        if faces_only {
            continue;
        }
        // The whole photo, enlarged as for restoring.
        let scale = scale_for(&found);
        let size = (CROP as f32 * scale).round() as u32;
        let region = (CROP as f32 / shrink).round() as u32;
        let (ox, oy) = (
            (x0 as f32 / shrink).round() as u32,
            (y0 as f32 / shrink).round() as u32,
        );
        let original = imageops::crop_imm(&sharp, ox, oy, region, region).to_image();
        imageops::resize(&original, size, size, FilterType::Lanczos3)
            .save(out.join("whole-0-original.png"))?;
        let plain = imageops::resize(&degraded, size, size, FilterType::CatmullRom);
        plain.save(out.join("whole-1-plain.png"))?;
        let mut on_plain = plain.clone();
        paste_back(&mut on_plain, scale, &keep2, to_face);
        on_plain.save(out.join("whole-2-keep-2-on-plain.png"))?;
        let started = Instant::now();
        let upscaled = upscaler.upscale(&degraded)?;
        let esrgan_time = started.elapsed().as_secs_f32();
        let mut on_esrgan = imageops::resize(&upscaled, size, size, FilterType::Lanczos3);
        paste_back(&mut on_esrgan, scale, &keep2, to_face);
        on_esrgan.save(out.join("whole-3-keep-2-on-esrgan.png"))?;
        println!("{:<12} real-esrgan {esrgan_time:.1}s", "");
    }
    Ok(())
}

fn best_face(detector: &mut FaceDetector, photo: &Photo) -> Option<Face> {
    detector.find(photo).ok()?.into_iter().next()
}

/// Whether a lined-up face's fine detail is the original's, from what's left after taking
/// away a 2-pixel blur, inside the same oval as `shape_error`: the correlation (detail
/// invented in the wrong place counts against it, missing detail doesn't), and the root
/// mean square difference (missing and wrong detail both count).
fn detail_match(face: &Photo, truth: &Photo) -> (f32, f32) {
    // The detail in each pixel: the pixel less its blurred self, summed over the channels.
    let fine = |photo: &Photo| -> Vec<f64> {
        let smooth = imageops::blur(photo, 2.0);
        photo
            .pixels()
            .zip(smooth.pixels())
            .map(|(p, q)| (0..3).map(|c| f64::from(p[c]) - f64::from(q[c])).sum())
            .collect()
    };
    let (a, b) = (fine(face), fine(truth));
    let (mut ab, mut aa, mut bb, mut miss, mut n) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let width = face.width();
    for (i, (va, vb)) in a.iter().zip(&b).enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        if in_oval(x, y) {
            ab += va * vb;
            aa += va * va;
            bb += vb * vb;
            miss += (va - vb) * (va - vb);
            n += 1.0;
        }
    }
    (
        (ab / (aa * bb).sqrt().max(f64::EPSILON)) as f32,
        (miss / n.max(1.0)).sqrt() as f32,
    )
}

/// The eyes, nose and mouth of a lined-up 512 x 512 face.
fn in_oval(x: u32, y: u32) -> bool {
    let (dx, dy) = ((x as f32 - 256.0) / 150.0, (y as f32 - 290.0) / 190.0);
    dx * dx + dy * dy <= 1.0
}

/// How far a lined-up face's broad shapes and shading are from the original's: the root
/// mean square difference, on a 0 to 255 scale, after blurring away fine detail (which a
/// restorer invents and can't be expected to match pixel for pixel), inside an oval
/// around the eyes, nose and mouth.
fn shape_error(face: &Photo, truth: &Photo) -> f32 {
    let (a, b) = (imageops::blur(face, 3.0), imageops::blur(truth, 3.0));
    let (mut sum, mut count) = (0.0f64, 0u32);
    for (x, y, pa) in a.enumerate_pixels() {
        if !in_oval(x, y) {
            continue;
        }
        let pb = b.get_pixel(x, y);
        for c in 0..3 {
            let d = f64::from(pa[c]) - f64::from(pb[c]);
            sum += d * d;
            count += 1;
        }
    }
    (sum / f64::from(count.max(1))).sqrt() as f32
}
