use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use headshot_core::{
    Backdrop, Mask, Nudge, Photo, PresetLibrary, ScaleBy, Segmenter, analyse, compose, cutout,
    default_model_path, frame, load,
};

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
        #[command(flatten)]
        io: InputOutput,

        /// Also write the mask as <name>.mask.png next to each cut-out.
        #[arg(long)]
        mask: bool,
    },

    /// Frame the person on a preset's background and write a PNG.
    Compose {
        #[command(flatten)]
        io: InputOutput,

        /// Preset name (see `headshot presets`).
        #[arg(short, long)]
        preset: String,

        /// Presets file. Defaults to presets.json in the app's config folder.
        #[arg(long)]
        presets: Option<PathBuf>,

        /// Which measurement sets the person's size.
        #[arg(long, value_enum, default_value_t = ScaleByArg::HeadHeight)]
        scale_by: ScaleByArg,

        /// Leave the background transparent instead of drawing the preset's.
        #[arg(long)]
        transparent: bool,

        /// Move right by this fraction of the canvas width (negative moves left).
        #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
        nudge_x: f32,

        /// Move down by this fraction of the canvas height (negative moves up).
        #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
        nudge_y: f32,

        /// Enlarge (above 1) or shrink (below 1) the person.
        #[arg(long, default_value_t = 1.0)]
        zoom: f32,
    },

    /// List the presets and where the presets file lives.
    Presets {
        /// Presets file. Defaults to presets.json in the app's config folder.
        #[arg(long)]
        presets: Option<PathBuf>,
    },
}

#[derive(Args)]
struct InputOutput {
    /// Photos to process.
    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// Output file. Only valid with a single input.
    #[arg(short, long, conflicts_with = "out_dir")]
    output: Option<PathBuf>,

    /// Output folder.
    #[arg(long)]
    out_dir: Option<PathBuf>,

    /// ONNX model to use. Defaults to the lite model in models/.
    #[arg(long)]
    model: Option<PathBuf>,

    /// Reuse masks from this folder (<name>.mask.png), and save new ones there.
    /// Skips the model for photos already segmented.
    #[arg(long)]
    mask_cache: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum ScaleByArg {
    HeadHeight,
    HeadWidth,
}

impl From<ScaleByArg> for ScaleBy {
    fn from(arg: ScaleByArg) -> Self {
        match arg {
            ScaleByArg::HeadHeight => Self::HeadHeight,
            ScaleByArg::HeadWidth => Self::HeadWidth,
        }
    }
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Cutout { io, mask } => run_cutout(&io, mask),
        Command::Compose {
            io,
            preset,
            presets,
            scale_by,
            transparent,
            nudge_x,
            nudge_y,
            zoom,
        } => {
            let nudge = Nudge {
                x: nudge_x,
                y: nudge_y,
                zoom,
            };
            run_compose(&io, &preset, presets, scale_by.into(), transparent, nudge)
        }
        Command::Presets { presets } => run_presets(presets),
    }
}

/// Loads each photo with its mask, from the cache or the model, and hands them on.
fn for_each_photo(
    io: &InputOutput,
    output_suffix: &str,
    mut handle: impl FnMut(&Path, Photo, Mask, PathBuf) -> Result<()>,
) -> Result<()> {
    if io.output.is_some() && io.inputs.len() > 1 {
        bail!("-o/--output takes a single input; use --out-dir for several");
    }
    if io.output.is_none() && io.out_dir.is_none() {
        bail!("give -o <file> or --out-dir <folder>");
    }
    for dir in [&io.out_dir, &io.mask_cache].into_iter().flatten() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }

    let mut segmenter: Option<Segmenter> = None;
    for input in &io.inputs {
        let target = match (&io.output, &io.out_dir) {
            (Some(file), _) => file.clone(),
            (None, Some(dir)) => dir.join(format!("{}.{output_suffix}.png", stem(input))),
            (None, None) => unreachable!("checked above"),
        };
        let photo = load(input)?;

        let cached = io
            .mask_cache
            .as_ref()
            .map(|dir| dir.join(format!("{}.mask.png", stem(input))));
        let mask = match cached.as_ref().filter(|path| path.exists()) {
            Some(path) => {
                let mask = image::open(path)
                    .with_context(|| format!("reading cached mask {}", path.display()))?
                    .into_luma8();
                if mask.dimensions() != photo.dimensions() {
                    bail!(
                        "cached mask {} doesn't match the photo's size; delete it",
                        path.display()
                    );
                }
                mask
            }
            None => {
                let segmenter = match &mut segmenter {
                    Some(segmenter) => segmenter,
                    None => {
                        let started = Instant::now();
                        let model = io.model.clone().unwrap_or_else(default_model_path);
                        let loaded = Segmenter::new(&model)?;
                        eprintln!("model loaded in {:.2}s", started.elapsed().as_secs_f32());
                        segmenter.insert(loaded)
                    }
                };
                let started = Instant::now();
                let mask = segmenter.segment(&photo)?;
                eprintln!(
                    "{}: segmented in {:.2}s",
                    input.display(),
                    started.elapsed().as_secs_f32()
                );
                if let Some(path) = &cached {
                    mask.save(path)
                        .with_context(|| format!("writing {}", path.display()))?;
                }
                mask
            }
        };

        handle(input, photo, mask, target)?;
    }
    Ok(())
}

fn run_cutout(io: &InputOutput, write_mask: bool) -> Result<()> {
    for_each_photo(io, "cutout", |input, photo, mask, target| {
        cutout(&photo, &mask)
            .save(&target)
            .with_context(|| format!("writing {}", target.display()))?;
        if write_mask {
            let mask_path = target.with_file_name(format!("{}.mask.png", stem(input)));
            mask.save(&mask_path)
                .with_context(|| format!("writing {}", mask_path.display()))?;
        }
        eprintln!("{} -> {}", input.display(), target.display());
        Ok(())
    })
}

fn run_compose(
    io: &InputOutput,
    preset_name: &str,
    presets: Option<PathBuf>,
    scale_by: ScaleBy,
    transparent: bool,
    nudge: Nudge,
) -> Result<()> {
    let library = load_presets(presets)?;
    let Some(preset) = library.find(preset_name) else {
        let names: Vec<_> = library.presets.iter().map(|p| p.name.as_str()).collect();
        bail!(
            "no preset called '{preset_name}'. Available: {}",
            names.join(", ")
        );
    };
    let backdrop = if transparent {
        Backdrop::Transparent
    } else {
        Backdrop::from_background(&preset.background, library.base_dir())?
    };
    let size = (preset.width, preset.height);

    for_each_photo(io, "composed", |input, photo, mask, target| {
        let Some(subject) = analyse(&mask) else {
            eprintln!("{}: no person found, skipped", input.display());
            return Ok(());
        };
        let framing = frame(&subject, &preset.framing, size.0, size.1, scale_by);
        let placement = framing.nudged(nudge, size.0, size.1);
        let notes = framing.notes_for(&subject, placement, size.0, size.1);
        compose(&photo, &mask, &backdrop, placement, size, preset.circle)
            .save(&target)
            .with_context(|| format!("writing {}", target.display()))?;

        let fmt = |v: Option<f32>| v.map_or("-".into(), |v| format!("{v:.0}"));
        eprintln!(
            "{}: head {}x{} | scaled by {:?} x{:.3}{} -> {}",
            input.display(),
            subject.head_width.round(),
            fmt(subject.head_height()),
            framing.scaled_by,
            placement.scale,
            if notes.is_empty() {
                String::new()
            } else {
                format!(" | check: {notes:?}")
            },
            target.display()
        );
        Ok(())
    })
}

fn run_presets(presets: Option<PathBuf>) -> Result<()> {
    let library = load_presets(presets)?;
    println!("{}", library.path.display());
    for preset in &library.presets {
        println!(
            "  {:<16} {}x{}{}",
            preset.name,
            preset.width,
            preset.height,
            if preset.circle { ", circle" } else { "" }
        );
    }
    Ok(())
}

fn load_presets(path: Option<PathBuf>) -> Result<PresetLibrary> {
    let path = match path {
        Some(path) => path,
        None => PresetLibrary::default_path().context("no config folder found for presets")?,
    };
    Ok(PresetLibrary::load_or_seed(&path)?)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "photo".into())
}
