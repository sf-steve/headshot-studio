//! Milestone 19's spike: runs each face restoration model on one photo and writes the
//! results side by side, enlarged so the face is about 512 pixels across.
//!
//!     cargo run --release -p headshot-cli --example restore_spike -- <photo> <out-dir>
//!
//! Needs the models in models/restore (see PLAN.md, milestone 19).

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, bail};
use headshot_core::{
    FaceDetector, FaceRestorer, Upscaler, align, default_face_model_path, load, paste_back,
    scale_for,
};
use image::imageops::{self, FilterType};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [photo_path, out_dir] = args.as_slice() else {
        bail!("usage: restore_spike <photo> <out-dir>");
    };
    let out = PathBuf::from(out_dir);
    std::fs::create_dir_all(&out)?;
    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/restore");
    let photo = load(Path::new(photo_path))?;

    let started = Instant::now();
    let mut detector = FaceDetector::new(&default_face_model_path())?;
    let faces = detector.find(&photo)?;
    let face = faces.first().context("no face found")?;
    println!(
        "found {} face(s) in {:.2}s; best scores {:.2}, eyes {:.0}px apart",
        faces.len(),
        started.elapsed().as_secs_f32(),
        face.score,
        face.eye_distance()
    );
    let scale = scale_for(face);
    let (w, h) = (
        (photo.width() as f32 * scale).round() as u32,
        (photo.height() as f32 * scale).round() as u32,
    );
    println!("enlarging {scale:.2}x to {w} x {h}");
    let (aligned, to_face) = align(&photo, face);
    aligned.save(out.join("0-aligned-input.png"))?;

    // The two ways of enlarging the rest of the photo.
    let plain = imageops::resize(&photo, w, h, FilterType::CatmullRom);
    plain.save(out.join("1-plain-enlarge.png"))?;
    let started = Instant::now();
    let mut upscaler = Upscaler::new(&models.join("real_esrgan_x4_fp16.onnx"))?;
    let esrgan = imageops::resize(&upscaler.upscale(&photo)?, w, h, FilterType::Lanczos3);
    println!("real-esrgan: {:.2}s", started.elapsed().as_secs_f32());
    esrgan.save(out.join("2-real-esrgan.png"))?;

    let runs: [(&str, &str, f64); 6] = [
        ("3-gfpgan", "gfpgan_1.4.onnx", 0.0),
        ("4-codeformer-0.5", "codeformer.onnx", 0.5),
        ("5-codeformer-0.8", "codeformer.onnx", 0.8),
        ("6-gpen", "gpen_bfr_512.onnx", 0.0),
        ("7-restoreformer", "restoreformer_plus_plus.onnx", 0.0),
        ("8-gfpgan-on-esrgan", "gfpgan_1.4.onnx", 0.0),
    ];
    for (name, file, fidelity) in runs {
        let started = Instant::now();
        let mut restorer = FaceRestorer::new(&models.join(file))?;
        let loaded = started.elapsed().as_secs_f32();
        let restored = restorer.restore(&aligned, fidelity)?;
        restored.save(out.join(format!("{name}-face.png")))?;
        let mut result = if name.ends_with("esrgan") {
            esrgan.clone()
        } else {
            plain.clone()
        };
        paste_back(&mut result, scale, &restored, to_face);
        result.save(out.join(format!("{name}.png")))?;
        println!(
            "{name}: loaded in {loaded:.2}s, restored in {:.2}s",
            started.elapsed().as_secs_f32() - loaded
        );
    }
    Ok(())
}
