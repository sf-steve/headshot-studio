use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use headshot_core::{Segmenter, cutout, default_model_path, load};

#[derive(Parser)]
#[command(name = "headshot", about = "Headshot Studio from the command line")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Remove the background, writing a transparent PNG (and optionally the mask).
    Cutout {
        /// Photos to process.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,

        /// Output file. Only valid with a single input.
        #[arg(short, long, conflicts_with = "out_dir")]
        output: Option<PathBuf>,

        /// Output folder: writes <name>.cutout.png for each input.
        #[arg(long)]
        out_dir: Option<PathBuf>,

        /// Also write the mask as <name>.mask.png next to each cut-out.
        #[arg(long)]
        mask: bool,

        /// ONNX model to use. Defaults to the lite model in models/.
        #[arg(long)]
        model: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Cutout {
            inputs,
            output,
            out_dir,
            mask,
            model,
        } => run_cutout(&inputs, output, out_dir, mask, model),
    }
}

fn run_cutout(
    inputs: &[PathBuf],
    output: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    write_mask: bool,
    model: Option<PathBuf>,
) -> Result<()> {
    if output.is_some() && inputs.len() > 1 {
        bail!("-o/--output takes a single input; use --out-dir for several");
    }
    if output.is_none() && out_dir.is_none() {
        bail!("give -o <file> or --out-dir <folder>");
    }
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }

    let model = model.unwrap_or_else(default_model_path);
    let started = Instant::now();
    let mut segmenter = Segmenter::new(&model)?;
    eprintln!("model loaded in {:.2}s", started.elapsed().as_secs_f32());

    for input in inputs {
        let target = match (&output, &out_dir) {
            (Some(file), _) => file.clone(),
            (None, Some(dir)) => dir.join(format!("{}.cutout.png", stem(input))),
            (None, None) => unreachable!("checked above"),
        };

        let photo = load(input)?;
        let started = Instant::now();
        let mask = segmenter.segment(&photo)?;
        let seconds = started.elapsed().as_secs_f32();

        cutout(&photo, &mask)
            .save(&target)
            .with_context(|| format!("writing {}", target.display()))?;
        if write_mask {
            let mask_path = target.with_file_name(format!("{}.mask.png", stem(input)));
            mask.save(&mask_path)
                .with_context(|| format!("writing {}", mask_path.display()))?;
        }

        eprintln!(
            "{}: {}x{}, segmented in {seconds:.2}s -> {}",
            input.display(),
            photo.width(),
            photo.height(),
            target.display()
        );
    }
    Ok(())
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "photo".into())
}
