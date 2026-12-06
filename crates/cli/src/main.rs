use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use headshot_core::{
    Backdrop, Color, DEFAULT_NAME_PATTERN, ExportSettings, Face, FaceDetector, FaceSharpener,
    Format, Look, Mask, MaskCache, Nudge, Photo, PhotoSettings, PhotoStore, PngSize, Preset,
    PresetLibrary, Quality, Reduced, Segmenter, Source, Subject, analyse, apply_edits, cutout,
    default_face_model_path, default_model_path, default_sharpen_model_path, load, photos_in,
    plan_outputs, render, save_image,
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

        #[command(flatten)]
        export: ExportArgs,

        /// Move right by this fraction of the canvas width (negative moves left). With
        /// --nudge-y and --zoom, replaces the position saved in the app.
        #[arg(long, allow_negative_numbers = true)]
        nudge_x: Option<f32>,

        /// Move down by this fraction of the canvas height (negative moves up).
        #[arg(long, allow_negative_numbers = true)]
        nudge_y: Option<f32>,

        /// Enlarge (above 1) or shrink (below 1) the person.
        #[arg(long)]
        zoom: Option<f32>,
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

        #[command(flatten)]
        export: ExportArgs,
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

    /// Folder of photo settings made in the app (position and touch-ups). Defaults to the
    /// app's own.
    #[arg(long)]
    photo_settings: Option<PathBuf>,

    /// Size heads from the cut-out alone, without finding the face (set HEADSHOT_FACE_MODEL
    /// to use another face model).
    #[arg(long)]
    no_faces: bool,

    /// Sharpen every photo's face, as "Sharpen face" in the app does (photos with it ticked
    /// there are sharpened anyway). Needs the face sharpening model
    /// (scripts/fetch-model.sh sharpen).
    #[arg(long)]
    sharpen_face: bool,
}

#[derive(Args)]
struct LookArgs {
    /// Preset name (see `headshot presets`). Repeat to export with several presets.
    #[arg(short, long, required = true)]
    preset: Vec<String>,

    /// Presets file. Defaults to presets.json in the app's config folder.
    #[arg(long)]
    presets: Option<PathBuf>,

    /// Leave the background transparent instead of drawing the preset's.
    #[arg(long)]
    transparent: bool,
}

#[derive(Args)]
struct ExportArgs {
    /// File format. Defaults to the -o file's extension, or PNG.
    #[arg(long, value_enum)]
    format: Option<FormatArg>,

    /// PNG colours: full, or smallest (at most 256 colours, like TinyPNG: files about
    /// 70% smaller, dithered so gradients stay smooth).
    #[arg(long, value_enum, default_value_t = PngArg::Full)]
    png: PngArg,

    /// JPEG quality, 1 to 100.
    #[arg(long, default_value_t = 90, value_parser = clap::value_parser!(u8).range(1..=100))]
    quality: u8,

    /// Colour behind transparent parts of a JPEG, as #rrggbb.
    #[arg(long, default_value = "#ffffff", value_parser = parse_color)]
    fill: Color,

    /// Also write a copy with this long edge in pixels. Repeat for several sizes.
    #[arg(long = "size")]
    sizes: Vec<u32>,

    /// File names, from {photo}, {preset} and {size}.
    #[arg(long, default_value = DEFAULT_NAME_PATTERN)]
    name: String,

    /// Put each preset's files in a folder named after the preset.
    #[arg(long)]
    folder_per_preset: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum FormatArg {
    Png,
    Jpeg,
}

#[derive(Clone, Copy, ValueEnum)]
enum PngArg {
    Full,
    Smallest,
}

impl ExportArgs {
    /// The settings these options ask for. `file` is the -o file, if there is one.
    fn settings(&self, file: Option<&Path>) -> Result<ExportSettings> {
        let from_extension = file
            .and_then(|f| f.extension())
            .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
        let format = match self.format {
            Some(FormatArg::Png) => Format::Png,
            Some(FormatArg::Jpeg) => Format::Jpeg,
            None if from_extension => Format::Jpeg,
            None => Format::Png,
        };
        let settings = ExportSettings {
            format,
            png_size: match self.png {
                PngArg::Full => PngSize::Full,
                PngArg::Smallest => PngSize::Smallest,
            },
            jpeg_quality: self.quality,
            jpeg_fill: self.fill,
            extra_sizes: ExportSettings::parse_sizes(
                &self
                    .sizes
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            )
            .map_err(anyhow::Error::msg)?,
            name_pattern: self.name.clone(),
            folder_per_preset: self.folder_per_preset,
            also_presets: Vec::new(),
        };
        if let Some(problem) = settings.name_problem() {
            bail!("--name: {problem}");
        }
        Ok(settings)
    }
}

fn parse_color(text: &str) -> std::result::Result<Color, String> {
    text.parse::<Color>().map_err(|e| e.to_string())
}

/// Where framed pictures go.
enum Destination {
    /// `-o`: exactly one file.
    File(PathBuf),
    /// `--out-dir`: named by the export settings.
    Folder(PathBuf),
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Cutout { io, engine, mask } => run_cutout(&io, &engine, mask),
        Command::Compose {
            io,
            engine,
            look,
            export,
            nudge_x,
            nudge_y,
            zoom,
        } => {
            let destination = match (&io.output, &io.out_dir) {
                (Some(_), _) if io.inputs.len() > 1 => {
                    bail!("-o/--output takes a single input; use --out-dir for several")
                }
                (Some(file), _) => Destination::File(file.clone()),
                (None, Some(dir)) => Destination::Folder(dir.clone()),
                (None, None) => bail!("give -o <file> or --out-dir <folder>"),
            };
            let settings = export.settings(io.output.as_deref())?;
            // Any of them replaces the saved position; the others take their defaults.
            let nudge = (nudge_x.is_some() || nudge_y.is_some() || zoom.is_some()).then(|| {
                let default = Nudge::default();
                Nudge {
                    x: nudge_x.unwrap_or(default.x),
                    y: nudge_y.unwrap_or(default.y),
                    zoom: zoom.unwrap_or(default.zoom),
                }
            });
            run_framed(&io.inputs, &destination, &engine, &look, &settings, nudge)
        }
        Command::Batch {
            folder,
            out_dir,
            engine,
            look,
            export,
        } => {
            let inputs = photos_in(&folder)?;
            if inputs.is_empty() {
                bail!("no JPEG or PNG photos in {}", folder.display());
            }
            let settings = export.settings(None)?;
            run_framed(
                &inputs,
                &Destination::Folder(out_dir),
                &engine,
                &look,
                &settings,
                None,
            )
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
    photos: Option<PhotoStore>,
    model_path: PathBuf,
    segmenter: Option<Segmenter>,
    /// The face model: `None` until it's first needed, then `Some(None)` if it isn't there
    /// or wasn't wanted.
    faces: Option<Option<FaceDetector>>,
    /// The face sharpening model, the same way.
    sharpener: Option<Option<FaceSharpener>>,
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
            photos: engine
                .photo_settings
                .clone()
                .or_else(PhotoStore::default_dir)
                .map(PhotoStore::new),
            model_path,
            segmenter: None,
            faces: engine.no_faces.then_some(None),
            sharpener: None,
        }
    }

    /// The faces in the photo, best first; none if there's no face model.
    fn faces(&mut self, input: &Path, photo: &Photo) -> Vec<Face> {
        let Some(detector) = self.faces.get_or_insert_with(open_faces) else {
            return Vec::new();
        };
        detector.find(photo).unwrap_or_else(|error| {
            eprintln!("{}: couldn't look for a face: {error}", input.display());
            Vec::new()
        })
    }

    /// The photo enlarged with the subject's face sharpened, and `mask` to match; `None`,
    /// saying why, if it can't be.
    fn sharpened(
        &mut self,
        input: &Path,
        (photo, mask): (&Photo, &Mask),
        subject: &Subject,
        faces: &[Face],
    ) -> Option<Reduced> {
        let Some(face) = subject.pick_face(faces, photo.width()) else {
            eprintln!("{}: no face found to sharpen", input.display());
            return None;
        };
        let sharpener = self.sharpener.get_or_insert_with(open_sharpener).as_mut()?;
        let started = Instant::now();
        match sharpener.sharpen(photo, mask, face) {
            Ok(Some(copy)) => {
                eprintln!(
                    "{}: face sharpened in {:.1}s (enlarged {:.1}x)",
                    input.display(),
                    started.elapsed().as_secs_f32(),
                    copy.factor
                );
                Some(copy)
            }
            Ok(None) => {
                eprintln!(
                    "{}: the face is big enough to be sharp already, so it's left as it is",
                    input.display()
                );
                None
            }
            Err(error) => {
                eprintln!("{}: couldn't sharpen the face: {error}", input.display());
                None
            }
        }
    }

    /// The photo and its mask, with any touch-ups made in the app, and what else was set
    /// for it there.
    fn load(&mut self, input: &Path) -> Result<(Photo, Mask, PhotoSettings)> {
        let (photo, mut mask) = self.load_untouched(input)?;
        let settings = self
            .photos
            .as_ref()
            .map(|store| store.get(input))
            .unwrap_or_default();
        if !settings.edits.is_empty() {
            eprintln!(
                "{}: {} touch-ups applied",
                input.display(),
                settings.edits.len()
            );
            apply_edits(&mut mask, &settings.edits, 1.0);
        }
        Ok((photo, mask, settings))
    }

    fn load_untouched(&mut self, input: &Path) -> Result<(Photo, Mask)> {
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
                    "model {} loaded in {:.2}s, running on the {}",
                    self.model_path.display(),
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

/// The face model if it's there, saying so if it isn't or won't load.
fn open_faces() -> Option<FaceDetector> {
    let path = default_face_model_path();
    match FaceDetector::open_if_present(&path) {
        Ok(Some(detector)) => Some(detector),
        Ok(None) => {
            eprintln!(
                "no face model at {}, so heads are sized from the cut-out alone \
                 (scripts/fetch-model.sh fetches it)",
                path.display()
            );
            None
        }
        Err(error) => {
            eprintln!("couldn't load the face model {}: {error}", path.display());
            None
        }
    }
}

/// The face sharpening model if it's there, saying so if it isn't or won't load.
fn open_sharpener() -> Option<FaceSharpener> {
    let path = default_sharpen_model_path();
    if !path.is_file() {
        eprintln!(
            "no face sharpening model at {}, so faces aren't sharpened \
             (scripts/fetch-model.sh sharpen fetches it)",
            path.display()
        );
        return None;
    }
    FaceSharpener::new(&path)
        .inspect_err(|error| {
            eprintln!(
                "couldn't load the face sharpening model {}: {error}",
                path.display()
            );
        })
        .ok()
}

fn run_cutout(io: &InputOutput, engine: &Engine, write_mask: bool) -> Result<()> {
    let targets = targets(io, |input| format!("{}.cutout.png", stem(input)))?;
    let mut masks = Masks::new(engine);
    for (input, target) in io.inputs.iter().zip(&targets) {
        let (photo, mask, _) = masks.load(input)?;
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
    destination: &Destination,
    engine: &Engine,
    look: &LookArgs,
    settings: &ExportSettings,
    nudge: Option<Nudge>,
) -> Result<()> {
    let library = load_presets(look.presets.clone())?;
    let presets = look
        .preset
        .iter()
        .map(|name| {
            library.find(name).with_context(|| {
                let names: Vec<_> = library.presets.iter().map(|p| p.name.as_str()).collect();
                format!("no preset called '{name}'. Available: {}", names.join(", "))
            })
        })
        .collect::<Result<Vec<&Preset>>>()?;
    let backdrops = presets
        .iter()
        .map(|preset| {
            if look.transparent {
                Ok(Backdrop::Transparent)
            } else {
                Backdrop::from_background(&preset.background, library.base_dir())
            }
        })
        .collect::<headshot_core::Result<Vec<_>>>()?;

    let plan = plan_outputs(inputs, &presets, settings);
    if let Destination::File(_) = destination
        && plan.first().is_some_and(|outputs| outputs.len() > 1)
    {
        bail!("-o writes one file; with several presets or sizes, use --out-dir");
    }

    let mut masks = Masks::new(engine);
    let (mut files, mut done, mut to_check, mut failed) = (0, 0, Vec::new(), Vec::new());
    for (input, outputs) in inputs.iter().zip(&plan) {
        let (photo, mask, saved) = match masks.load(input) {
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
        let faces = masks.faces(input, &photo);
        let subject = subject.with_face(&faces, photo.width());
        // Sharpened from the touched-up mask, so the touch-ups come along; the person is
        // measured on the photo itself either way, so the framing doesn't change.
        let sharpened = (saved.sharpen_face || engine.sharpen_face)
            .then(|| masks.sharpened(input, (&photo, &mask), &subject, &faces))
            .flatten();
        let source = match &sharpened {
            Some(copy) => Source {
                photo: &copy.photo,
                mask: &copy.mask,
                factor: copy.factor,
                subject: &subject,
                adjust: saved.adjust,
            },
            None => Source {
                photo: &photo,
                mask: &mask,
                factor: 1.0,
                subject: &subject,
                adjust: saved.adjust,
            },
        };
        let nudge = nudge.unwrap_or(saved.nudge);
        let mut notes = Vec::new();
        let mut photo_failed = false;
        for output in outputs {
            let look = Look {
                preset: presets[output.preset],
                backdrop: &backdrops[output.preset],
            };
            let rendered = render(source, look, nudge, output.size, Quality::Final);
            let target = match destination {
                Destination::File(file) => file.clone(),
                Destination::Folder(dir) => dir.join(&output.path),
            };
            if let Err(error) = save_image(&rendered.image, &target, settings) {
                eprintln!("{}: {error}", input.display());
                photo_failed = true;
                continue;
            }
            files += 1;
            eprintln!("{} -> {}", input.display(), target.display());
            for note in rendered.notes.iter().map(|n| n.message()) {
                if !notes.contains(&note) {
                    notes.push(note);
                }
            }
        }
        for note in &notes {
            eprintln!("    check: {note}");
        }
        if !outputs.is_empty() && !photo_failed {
            done += 1;
        }
        if photo_failed {
            failed.push(input);
        } else if !notes.is_empty() {
            to_check.push(input);
        }
    }

    if inputs.len() > 1 || files > 1 {
        eprintln!(
            "\nWrote {files} files for {done} of {} photos.",
            inputs.len()
        );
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
