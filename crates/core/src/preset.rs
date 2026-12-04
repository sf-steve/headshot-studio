use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Color, Error, Result};

/// A named look: canvas size, background, framing and crop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    #[serde(default = "default_side")]
    pub width: u32,
    #[serde(default = "default_side")]
    pub height: u32,
    pub background: Background,
    #[serde(default)]
    pub framing: FramingTargets,
    /// Crop to the largest circle that fits the canvas, with transparent corners.
    #[serde(default)]
    pub circle: bool,
}

fn default_side() -> u32 {
    1000
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Background {
    Solid {
        color: Color,
    },
    /// Angle follows CSS: 180 runs top to bottom, 90 left to right.
    Gradient {
        from: Color,
        to: Color,
        #[serde(default = "default_angle")]
        angle: f32,
    },
    /// The image path is relative to the presets file.
    Pattern {
        image: PathBuf,
        #[serde(default)]
        fit: PatternFit,
    },
}

fn default_angle() -> f32 {
    180.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternFit {
    /// Repeat the image at its own size.
    #[default]
    Tile,
    /// Scale the image to cover the canvas, cropping the overflow.
    Cover,
}

/// Where the head should land, as fractions of the canvas height.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FramingTargets {
    /// Gap above the top of the head.
    pub top_margin: f32,
    /// Height of the head, from its top to the narrowest point of the neck.
    pub head_size: f32,
}

impl Default for FramingTargets {
    fn default() -> Self {
        Self {
            top_margin: 0.12,
            head_size: 0.34,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PresetFile {
    pub presets: Vec<Preset>,
}

/// The presets file, loaded.
#[derive(Debug)]
pub struct PresetLibrary {
    pub path: PathBuf,
    pub presets: Vec<Preset>,
}

impl PresetLibrary {
    /// `presets.json` in the app's config directory
    /// (`~/Library/Application Support/Headshot-Studio` on macOS).
    pub fn default_path() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("presets.json"))
    }

    /// Loads the file, first writing placeholder presets if it doesn't exist yet.
    pub fn load_or_seed(path: &Path) -> Result<Self> {
        if !path.exists() {
            seed(path)?;
        }
        Self::load(path)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let io_err = |source| Error::Io {
            path: path.to_owned(),
            source,
        };
        let text = std::fs::read_to_string(path).map_err(io_err)?;
        let file: PresetFile = serde_json::from_str(&text).map_err(|source| Error::Presets {
            path: path.to_owned(),
            source,
        })?;
        Ok(Self {
            path: path.to_owned(),
            presets: file.presets,
        })
    }

    /// Folder that pattern image paths are relative to.
    pub fn base_dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Finds a preset by name, ignoring case.
    pub fn find(&self, name: &str) -> Option<&Preset> {
        self.presets
            .iter()
            .find(|preset| preset.name.eq_ignore_ascii_case(name))
    }

    /// Writes the presets back to the file. It's written beside the file first and then
    /// moved over it, so a crash part-way can't leave a half-written file.
    pub fn save(&self) -> Result<()> {
        let json = serde_json::to_string_pretty(&PresetFile {
            presets: self.presets.clone(),
        })
        .map_err(|source| Error::Presets {
            path: self.path.clone(),
            source,
        })?;
        write_safely(&self.path, (json + "\n").as_bytes())
    }

    /// Why `name` can't be used for the preset at `index`, if it can't. Names are
    /// compared ignoring case, as the command line finds presets that way.
    pub fn name_problem(&self, name: &str, index: usize) -> Option<&'static str> {
        let name = name.trim();
        if name.is_empty() {
            return Some("Give the preset a name.");
        }
        let taken = self
            .presets
            .iter()
            .enumerate()
            .any(|(i, other)| i != index && other.name.trim().eq_ignore_ascii_case(name));
        taken.then_some("Another preset already has this name.")
    }

    /// `base`, or `base 2`, `base 3`… : the first that no preset uses yet.
    pub fn unused_name(&self, base: &str) -> String {
        let free = |name: &str| self.find(name).is_none();
        if free(base) {
            return base.to_owned();
        }
        (2..)
            .map(|n| format!("{base} {n}"))
            .find(|name| free(name))
            .unwrap_or_default()
    }

    /// Copies an image into the `backgrounds` folder beside the presets file and returns
    /// its path relative to the file, ready for a `Background::Pattern`. Copying keeps
    /// presets working when the original moves, and lets them be shared. An image already
    /// there with the same name and contents is reused; a different one keeps its place
    /// and the new one gets a numbered name.
    pub fn import_background(&self, source: &Path) -> Result<PathBuf> {
        crate::load(source)?; // refuse anything that isn't a readable image
        let bytes = std::fs::read(source).map_err(|e| Error::Io {
            path: source.to_owned(),
            source: e,
        })?;
        let folder = self.base_dir().join(BACKGROUNDS);
        std::fs::create_dir_all(&folder).map_err(|source| Error::Write {
            path: folder.clone(),
            source,
        })?;
        let file_name = source
            .file_name()
            .map_or_else(|| "background".into(), |n| n.to_string_lossy().into_owned());
        let name = free_file_name(&folder, &file_name, &bytes);
        let target = folder.join(&name);
        if !target.exists() {
            std::fs::write(&target, &bytes).map_err(|source| Error::Write {
                path: target.clone(),
                source,
            })?;
        }
        Ok(Path::new(BACKGROUNDS).join(name))
    }
}

/// Writes a file beside `path` first and then moves it into place, so a crash part-way
/// can't leave a half-written file.
pub(crate) fn write_safely(path: &Path, contents: &[u8]) -> Result<()> {
    let write_err = |path: &Path| {
        let path = path.to_owned();
        move |source| Error::Write { path, source }
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(write_err(dir))?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".saving");
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, contents).map_err(write_err(&temporary))?;
    std::fs::rename(&temporary, path).map_err(write_err(path))
}

/// The app's config folder (`~/Library/Application Support/Headshot-Studio` on macOS).
pub(crate) fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Headshot Studio").map(|d| d.config_dir().to_owned())
}

/// Folder beside the presets file that holds background images.
pub(crate) const BACKGROUNDS: &str = "backgrounds";

/// A name in `folder` for a file called `file_name`: that name if it's free or already
/// holds these exact bytes, otherwise `name-2.png`, `name-3.png` and so on.
pub(crate) fn free_file_name(folder: &Path, file_name: &str, bytes: &[u8]) -> String {
    numbered_names(file_name)
        .find(|name| {
            let path = folder.join(name);
            !path.exists() || std::fs::read(&path).is_ok_and(|existing| existing == bytes)
        })
        .unwrap_or_default()
}

/// `name.png`, then `name-2.png`, `name-3.png`…
pub(crate) fn numbered_names(file_name: &str) -> impl Iterator<Item = String> {
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map_or_else(|| "background".into(), |s| s.to_string_lossy().into_owned());
    let extension = path
        .extension()
        .map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    std::iter::once(format!("{stem}{extension}"))
        .chain((2..).map(move |n| format!("{stem}-{n}{extension}")))
}

/// Placeholder brand presets, one of each background type.
fn seed_presets() -> Vec<Preset> {
    let navy: Color = Color([0x1e, 0x3a, 0x5f]);
    vec![
        Preset {
            name: "Navy".into(),
            width: 1000,
            height: 1000,
            background: Background::Solid { color: navy },
            framing: FramingTargets::default(),
            circle: false,
        },
        Preset {
            name: "Sunrise".into(),
            width: 1000,
            height: 1000,
            background: Background::Gradient {
                from: Color([0xf6, 0xd3, 0x65]),
                to: Color([0xfd, 0xa0, 0x85]),
                angle: 160.0,
            },
            framing: FramingTargets::default(),
            circle: false,
        },
        Preset {
            name: "Dots".into(),
            width: 1000,
            height: 1000,
            background: Background::Pattern {
                image: "patterns/dots.png".into(),
                fit: PatternFit::Tile,
            },
            framing: FramingTargets::default(),
            circle: false,
        },
        Preset {
            name: "Navy circle".into(),
            width: 800,
            height: 800,
            background: Background::Solid { color: navy },
            framing: FramingTargets {
                top_margin: 0.14,
                head_size: 0.38,
            },
            circle: true,
        },
    ]
}

fn seed(path: &Path) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let io_err = |path: &Path| {
        let path = path.to_owned();
        move |source| Error::Write { path, source }
    };

    let patterns = dir.join("patterns");
    std::fs::create_dir_all(&patterns).map_err(io_err(&patterns))?;
    let dots = patterns.join("dots.png");
    dots_tile().save(&dots).map_err(|source| Error::Encode {
        path: dots.clone(),
        source,
    })?;

    let json = serde_json::to_string_pretty(&PresetFile {
        presets: seed_presets(),
    })
    .map_err(|source| Error::Presets {
        path: path.to_owned(),
        source,
    })?;
    std::fs::write(path, json).map_err(io_err(path))
}

/// A soft dot on a pale tile, for the placeholder pattern preset.
fn dots_tile() -> image::RgbImage {
    const SIZE: u32 = 48;
    const RADIUS: f32 = 6.0;
    let paper: [u8; 3] = [0xee, 0xf2, 0xf7];
    let ink: [u8; 3] = [0xc9, 0xd6, 0xe8];
    image::RgbImage::from_fn(SIZE, SIZE, |x, y| {
        let centre = SIZE as f32 / 2.0;
        let distance =
            ((x as f32 + 0.5 - centre).powi(2) + (y as f32 + 0.5 - centre).powi(2)).sqrt();
        let coverage = (RADIUS + 0.5 - distance).clamp(0.0, 1.0);
        image::Rgb(std::array::from_fn(|c| {
            (f32::from(paper[c]) + (f32::from(ink[c]) - f32::from(paper[c])) * coverage).round()
                as u8
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_background_type_and_fills_in_defaults() {
        let json = r##"{ "presets": [
            { "name": "A", "background": { "type": "solid", "color": "#123456" } },
            { "name": "B", "width": 600, "height": 400, "circle": true,
              "background": { "type": "gradient", "from": "#000", "to": "#fff", "angle": 90 },
              "framing": { "head_size": 0.4 } },
            { "name": "C", "background": { "type": "pattern", "image": "p.png", "fit": "cover" } }
        ] }"##;
        let file: PresetFile = serde_json::from_str(json).unwrap();
        let [a, b, c] = file.presets.as_slice() else {
            panic!("expected three presets")
        };

        assert_eq!((a.width, a.height, a.circle), (1000, 1000, false));
        assert_eq!(a.framing, FramingTargets::default());
        assert!(matches!(b.background, Background::Gradient { angle, .. } if angle == 90.0));
        assert!(b.circle);
        // Unset framing fields keep their defaults.
        assert_eq!(b.framing.top_margin, FramingTargets::default().top_margin);
        assert!(matches!(
            c.background,
            Background::Pattern {
                fit: PatternFit::Cover,
                ..
            }
        ));
    }

    #[test]
    fn a_bad_colour_is_an_error_not_a_default() {
        let json = r#"{ "presets": [ { "name": "A", "background": { "type": "solid", "color": "navy" } } ] }"#;
        assert!(serde_json::from_str::<PresetFile>(json).is_err());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("headshot-presets-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saved_presets_load_back_the_same() {
        let dir = temp_dir("save");
        let path = dir.join("presets.json");
        let mut library = PresetLibrary::load_or_seed(&path).unwrap();
        library.presets[0].name = "Renamed".into();
        library.presets[0].circle = true;
        library.presets.remove(1);
        library.save().unwrap();

        let reloaded = PresetLibrary::load(&path).unwrap();
        assert_eq!(reloaded.presets, library.presets);
        assert!(!dir.join("presets.json.saving").exists(), "no leftovers");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_must_be_filled_in_and_unique_ignoring_case() {
        let library = PresetLibrary {
            path: PathBuf::from("presets.json"),
            presets: seed_presets(),
        };
        // The preset at index 0 is "Navy".
        assert_eq!(
            library.name_problem("Navy", 0),
            None,
            "keeping its own name"
        );
        assert_eq!(library.name_problem("Brand", 0), None);
        assert!(library.name_problem("  ", 0).is_some());
        assert!(library.name_problem("navy circle", 0).is_some());
        assert!(library.name_problem(" NAVY ", 1).is_some());

        assert_eq!(library.unused_name("Brand"), "Brand");
        assert_eq!(library.unused_name("Navy"), "Navy 2");
    }

    #[test]
    fn imported_backgrounds_are_copied_in_and_never_overwrite_another() {
        let dir = temp_dir("import");
        let library = PresetLibrary {
            path: dir.join("presets.json"),
            presets: Vec::new(),
        };
        let (first, second) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let red = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 0, 0]));
        let blue = image::RgbImage::from_pixel(4, 4, image::Rgb([0, 0, 200]));
        red.save(first.join("brand.png")).unwrap();
        blue.save(second.join("brand.png")).unwrap();

        let a = library.import_background(&first.join("brand.png")).unwrap();
        assert_eq!(a, Path::new("backgrounds/brand.png"));
        // The same image again is reused, not copied twice.
        assert_eq!(
            library.import_background(&first.join("brand.png")).unwrap(),
            a
        );
        // A different image with the same name gets its own name.
        let b = library
            .import_background(&second.join("brand.png"))
            .unwrap();
        assert_eq!(b, Path::new("backgrounds/brand-2.png"));

        let load = |p: &Path| crate::load(&library.base_dir().join(p)).unwrap();
        assert_eq!(load(&a).get_pixel(0, 0)[0], 200);
        assert_eq!(load(&b).get_pixel(0, 0)[2], 200);

        // Something that isn't an image is refused.
        std::fs::write(dir.join("notes.png"), b"not an image").unwrap();
        assert!(library.import_background(&dir.join("notes.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn seeding_writes_a_file_that_loads_back_with_its_pattern() {
        let dir = std::env::temp_dir().join(format!("headshot-presets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("presets.json");

        let library = PresetLibrary::load_or_seed(&path).unwrap();
        assert_eq!(library.presets, seed_presets());
        assert!(library.find("navy CIRCLE").is_some());
        assert!(dir.join("patterns/dots.png").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
