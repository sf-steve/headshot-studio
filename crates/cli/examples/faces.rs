//! Prints the faces YuNet finds in each photo beside the mask's measurements, for
//! calibrating face-based head sizing (PLAN.md, milestone 20; framing.rs,
//! `HEAD_PER_EYE_TO_MOUTH`):
//!
//!     cargo run --release -p headshot-cli --example faces -- <masks-dir> <photos...>
//!
//! Uses masks saved by `--mask-cache`.

use std::path::{Path, PathBuf};

use anyhow::Context;
use headshot_core::{
    FaceDetector, MaskCache, analyse, default_face_model_path, default_model_path, load,
};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let masks = MaskCache::new(
        PathBuf::from(args.next().context("give the masks folder first")?),
        &default_model_path(),
    );
    let mut detector = FaceDetector::new(&default_face_model_path())?;
    println!(
        "photo            neck  head_h   eyes  eye_mouth  box_h   h/eyes  h/e-m  h/box  score faces  (c-top)/em  em/eyes  inside"
    );
    for photo_path in args {
        let path = Path::new(&photo_path);
        let mask = masks
            .get(path)
            .with_context(|| format!("no mask for {photo_path}"))?;
        let subject = analyse(&mask).context("no person")?;
        let photo = load(path)?;
        let faces = detector.find(&photo)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let Some(face) = faces.first() else {
            println!("{name:<16} no face");
            continue;
        };
        let head = subject.head_height();
        let ratio = |v: f32| head.map_or("-".to_string(), |h| format!("{:.2}", h / v));
        println!(
            "{name:<16} {:<5} {:>6} {:>6.0} {:>9.0} {:>6.0}   {:>6} {:>6} {:>6} {:>5.2} {:>5}  {:>9.2}  {:>7.2}  {}",
            if subject.neck.is_some() { "yes" } else { "no" },
            head.map_or("-".to_string(), |h| format!("{h:.0}")),
            face.eye_distance(),
            face.eye_to_mouth(),
            face.bounds[3],
            ratio(face.eye_distance()),
            ratio(face.eye_to_mouth()),
            ratio(face.bounds[3]),
            face.score,
            faces.len(),
            (face.centre()[1] - subject.top) / face.eye_to_mouth(),
            face.eye_to_mouth() / face.eye_distance(),
            face.points.iter().all(|[x, y]| (0.0..subject.width).contains(x) && (0.0..subject.height).contains(y)),
        );
    }
    Ok(())
}
