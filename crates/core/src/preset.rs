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
struct PresetFile {
    presets: Vec<Preset>,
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
        directories::ProjectDirs::from("", "", "Headshot Studio")
            .map(|dirs| dirs.config_dir().join("presets.json"))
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
        move |source| Error::Io { path, source }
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
