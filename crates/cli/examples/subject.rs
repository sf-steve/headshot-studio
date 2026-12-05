//! Prints what framing measures in each photo, and where the default preset puts it:
//!
//!     cargo run --release -p headshot-cli --example subject -- <masks-dir> <photos...>
//!
//! Uses masks saved by `--mask-cache` (run `compose` or `batch` with it first).

use std::path::{Path, PathBuf};

use anyhow::Context;
use headshot_core::{FramingTargets, MaskCache, ScaleBy, analyse, default_model_path, frame};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let masks = MaskCache::new(
        PathBuf::from(args.next().context("give the masks folder first")?),
        &default_model_path(),
    );
    for photo in args {
        let mask = masks
            .get(Path::new(&photo))
            .with_context(|| format!("no saved mask for {photo}"))?;
        let subject = analyse(&mask).context("no person in the mask")?;
        println!("{photo}\n  {subject:?}");
        let framing = frame(
            &subject,
            &FramingTargets::default(),
            1000,
            1000,
            ScaleBy::HeadHeight,
        );
        println!("  {:?}\n  {:?}", framing.placement, framing.notes);
    }
    Ok(())
}
