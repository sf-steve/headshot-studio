use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use headshot_core::{
    Backdrop, Look, Mask, MaskCache, Nudge, OutputNames, Photo, PresetLibrary, Quality, Segmenter,
    Source, analyse, cutout, default_model_path, load, photos_in, render,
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

        #[command(flatten)]
        engine: Engine,

        /// Also write the mask as <name>.mask.png next to each cut-out.
        #[arg(long)]
        mask: bool,
    },

    /// Frame the person on a preset's background and write <photo>-<preset>.png.
    Compose {
        #[command(flatten)]
        io: InputOutput,

        #[command(flatten)]
        engine: Engine,

        #[command(flatten)]
        look: LookArgs,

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

    /// Frame every photo in a folder with one preset.
    Batch {
        /// Folder of JPEG and PNG photos (subfolders are ignored).
        folder: PathBuf,

        /// Where to write the <photo>-<preset>.png files.
        #[arg(long)]
        out_dir: PathBuf,

        #[command(flatten)]
        engine: Engine,

        #[command(flatten)]
        look: LookArgs,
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
}

#[derive(Args)]
struct Engine {
    /// ONNX model to use. Defaults to the first of the 512, portrait and lite models in models/.
    #[arg(long)]
    model: Option<PathBuf>,

    /// Folder of saved masks, shared with the app. Defaults to the app's cache folder.
    #[arg(long)]
    mask_cache: Option<PathBuf>,
}

#[derive(Args)]
struct LookArgs {
    /// Preset name (see `headshot presets`).
    #[arg(short, long)]
    preset: String,

    /// Presets file. Defaults to presets.json in the app's config folder.
    #[arg(long)]
    presets: Option<PathBuf>,

    /// Leave the background transparent instead of drawing the preset's.
    #[arg(long)]
    transparent: bool,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Cutout { io, engine, mask } => run_cutout(&io, &engine, mask),
        Command::Compose {
            io,
            engine,
            look,
            nudge_x,
            nudge_y,
            zoom,
        } => {
            let mut names = OutputNames::default();
            let targets = targets(&io, |input| names.next(input, &look.preset))?;
            let nudge = Nudge {
                x: nudge_x,
                y: nudge_y,
                zoom,
            };
            run_framed(&io.inputs, &targets, &engine, &look, nudge)
        }
        Command::Batch {
            folder,
            out_dir,
            engine,
            look,
        } => {
            let inputs = photos_in(&folder)?;
            if inputs.is_empty() {
                bail!("no JPEG or PNG photos in {}", folder.display());
            }
            create_dir(&out_dir)?;
            let mut names = OutputNames::default();
            let targets: Vec<_> = inputs
                .iter()
                .map(|input| out_dir.join(names.next(input, &look.preset)))
                .collect();
            run_framed(&inputs, &targets, &engine, &look, Nudge::default())
        }
        Command::Presets { presets } => run_presets(presets),
    }
}

/// Output paths for each input: `-o` for a single photo, or `name(input)` in `--out-dir`.
fn targets(io: &InputOutput, mut name: impl FnMut(&Path) -> String) -> Result<Vec<PathBuf>> {
    match (&io.output, &io.out_dir) {
        (Some(_), _) if io.inputs.len() > 1 => {
            bail!("-o/--output takes a single input; use --out-dir for several")
        }
        (Some(file), _) => Ok(vec![file.clone()]),
        (None, Some(dir)) => {
            create_dir(dir)?;
            Ok(io
                .inputs
                .iter()
                .map(|input| dir.join(name(input)))
                .collect())
        }
        (None, None) => bail!("give -o <file> or --out-dir <folder>"),
    }
}

/// Gets masks from the cache, running the model (loaded on first need) for the rest.
struct Masks {
    cache: Option<MaskCache>,
    model_path: PathBuf,
    segmenter: Option<Segmenter>,
}

impl Masks {
    fn new(engine: &Engine) -> Self {
        let model_path = engine.model.clone().unwrap_or_else(default_model_path);
        Self {
            cache: engine
                .mask_cache
                .clone()
                .or_else(MaskCache::default_dir)
                .map(|dir| MaskCache::new(dir, &model_path)),
            model_path,
            segmenter: None,
        }
    }

    fn load(&mut self, input: &Path) -> Result<(Photo, Mask)> {
        let photo = load(input)?;
        if let Some(mask) = self.cache.as_ref().and_then(|c| c.get(input))
            && mask.dimensions() == photo.dimensions()
        {
            return Ok((photo, mask));
        }

        let segmenter = match &mut self.segmenter {
            Some(segmenter) => segmenter,
            None => {
                let started = Instant::now();
                let loaded = Segmenter::new(&self.model_path)?;
                eprintln!(
                    "model loaded in {:.2}s, running on the {}",
                    started.elapsed().as_secs_f32(),
                    loaded.device().describe()
                );
                self.segmenter.insert(loaded)
            }
        };
        let started = Instant::now();
        let mask = segmenter.segment(&photo)?;
        eprintln!(
            "{}: segmented in {:.2}s",
            input.display(),
            started.elapsed().as_secs_f32()
        );
        if let Some(cache) = &self.cache
            && let Err(error) = cache.put(input, &mask)
        {
            eprintln!("warning: couldn't cache the mask: {error}");
        }
        Ok((photo, mask))
    }
}

fn run_cutout(io: &InputOutput, engine: &Engine, write_mask: bool) -> Result<()> {
    let targets = targets(io, |input| format!("{}.cutout.png", stem(input)))?;
    let mut masks = Masks::new(engine);
    for (input, target) in io.inputs.iter().zip(&targets) {
        let (photo, mask) = masks.load(input)?;
        save(&cutout(&photo, &mask), target)?;
        if write_mask {
            save(
                &mask,
                &target.with_file_name(format!("{}.mask.png", stem(input))),
            )?;
        }
        eprintln!("{} -> {}", input.display(), target.display());
    }
    Ok(())
}

fn run_framed(
    inputs: &[PathBuf],
    targets: &[PathBuf],
    engine: &Engine,
    look: &LookArgs,
    nudge: Nudge,
) -> Result<()> {
    let library = load_presets(look.presets.clone())?;
    let Some(preset) = library.find(&look.preset) else {
        let names: Vec<_> = library.presets.iter().map(|p| p.name.as_str()).collect();
        bail!(
            "no preset called '{}'. Available: {}",
            look.preset,
            names.join(", ")
        );
    };
    let backdrop = if look.transparent {
        Backdrop::Transparent
    } else {
        Backdrop::from_background(&preset.background, library.base_dir())?
    };
    let look = Look {
        preset,
        backdrop: &backdrop,
    };

    let mut masks = Masks::new(engine);
    let (mut written, mut to_check, mut failed) = (0, Vec::new(), Vec::new());
    for (input, target) in inputs.iter().zip(targets) {
        let (photo, mask) = match masks.load(input) {
            Ok(loaded) => loaded,
            Err(error) => {
                eprintln!("{}: {}", input.display(), describe(&error));
                failed.push(input);
                continue;
            }
        };
        let Some(subject) = analyse(&mask) else {
            eprintln!("{}: no person found, skipped", input.display());
            to_check.push(input);
            continue;
        };
        let source = Source {
            photo: &photo,
            mask: &mask,
            factor: 1.0,
            subject: &subject,
        };
        let rendered = render(
            source,
            look,
            nudge,
            (preset.width, preset.height),
            Quality::Final,
        );
        if let Err(error) = save(&rendered.image, target) {
            eprintln!("{}: {}", input.display(), describe(&error));
            failed.push(input);
            continue;
        }
        written += 1;

        let notes: Vec<_> = rendered.notes.iter().map(|n| n.message()).collect();
        eprintln!("{} -> {}", input.display(), target.display());
        for note in &notes {
            eprintln!("    check: {note}");
        }
        if !notes.is_empty() {
            to_check.push(input);
        }
    }

    if inputs.len() > 1 {
        eprintln!("\nWrote {written} of {}.", inputs.len());
        for (heading, list) in [("To check", &to_check), ("Failed", &failed)] {
            if !list.is_empty() {
                eprintln!("{heading} ({}):", list.len());
                for input in list {
                    eprintln!("  {}", input.display());
                }
            }
        }
    }
    if !failed.is_empty() {
        bail!("{} of {} photos failed", failed.len(), inputs.len());
    }
    Ok(())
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

fn save<P, C>(image: &image::ImageBuffer<P, C>, path: &Path) -> Result<()>
where
    P: image::PixelWithColorType,
    [P::Subpixel]: image::EncodableLayout,
    C: std::ops::Deref<Target = [P::Subpixel]>,
{
    image
        .save(path)
        .with_context(|| format!("writing {}", path.display()))
}

/// The error and its causes, skipping causes the message above already repeats.
fn describe(error: &anyhow::Error) -> String {
    let mut text = String::new();
    for cause in error.chain().map(ToString::to_string) {
        if !text.contains(&cause) {
            if !text.is_empty() {
                text.push_str(": ");
            }
            text.push_str(&cause);
        }
    }
    text
}

fn create_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "photo".into())
}
