//! What an export writes: which files, at which sizes, in which format, and the settings
//! that decide it. The app and the CLI both plan exports here, so they name files alike.

use std::collections::HashSet;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::{ImageFormat, RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::preset::{config_dir, write_safely};
use crate::{Color, Error, PngSize, Preset, Result, encode_png, scaled_size, slug};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Lossless, and keeps transparency.
    #[default]
    Png,
    /// Smaller files, no transparency: transparent parts get the fill colour.
    Jpeg,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpg",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
        }
    }
}

/// The parts a file name pattern can use.
pub const NAME_PARTS: [&str; 3] = ["{photo}", "{preset}", "{size}"];
pub const DEFAULT_NAME_PATTERN: &str = "{photo}-{preset}";

/// How exports are written. The app remembers these between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportSettings {
    pub format: Format,
    /// Full colour, or reduced to 256 colours for much smaller PNG files.
    pub png_size: PngSize,
    /// JPEG quality, 1 to 100.
    pub jpeg_quality: u8,
    /// What shows through the transparent parts of a JPEG: a circle's corners, or a
    /// transparent background.
    pub jpeg_fill: Color,
    /// Extra copies besides the preset's own size, each given as its long edge in pixels.
    pub extra_sizes: Vec<u32>,
    /// File names, from `{photo}`, `{preset}` and `{size}` (such as `1000x1000`).
    pub name_pattern: String,
    /// Put each preset's files in a folder named after the preset.
    pub folder_per_preset: bool,
    /// Presets to export with as well as the one on screen, by name.
    pub also_presets: Vec<String>,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            format: Format::Png,
            png_size: PngSize::Full,
            jpeg_quality: 90,
            jpeg_fill: Color([255, 255, 255]),
            extra_sizes: Vec::new(),
            name_pattern: DEFAULT_NAME_PATTERN.into(),
            folder_per_preset: false,
            also_presets: Vec::new(),
        }
    }
}

/// Extra sizes must be at least this many pixels on the long edge, and at most `MAX_SIZE`.
pub const MIN_SIZE: u32 = 16;
pub const MAX_SIZE: u32 = 10_000;

#[derive(Debug, Default, Serialize, Deserialize)]
struct SettingsFile {
    #[serde(default)]
    export: ExportSettings,
}

impl ExportSettings {
    /// `settings.json` in the app's config folder, beside `presets.json`.
    pub fn default_path() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("settings.json"))
    }

    /// The saved settings, or the defaults if nothing has been saved yet.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        })?;
        let file: SettingsFile = serde_json::from_str(&text).map_err(|source| Error::Settings {
            path: path.to_owned(),
            source,
        })?;
        Ok(file.export)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(&SettingsFile {
            export: self.clone(),
        })
        .map_err(|source| Error::Settings {
            path: path.to_owned(),
            source,
        })?;
        write_safely(path, (json + "\n").as_bytes())
    }

    /// The sizes to write for `preset`: its own first, then each extra size in the
    /// preset's shape, skipping repeats.
    pub fn sizes(&self, preset: &Preset) -> Vec<(u32, u32)> {
        let mut sizes = vec![(preset.width, preset.height)];
        for &edge in &self.extra_sizes {
            let size = scaled_size(preset, edge.clamp(MIN_SIZE, MAX_SIZE));
            if !sizes.contains(&size) {
                sizes.push(size);
            }
        }
        sizes
    }

    /// Why the file name pattern can't be used, if it can't.
    pub fn name_problem(&self) -> Option<String> {
        let pattern = &self.name_pattern;
        if !pattern.contains("{photo}") {
            return Some("File names need {photo}, or every photo would get the same name.".into());
        }
        let mut rest = pattern.as_str();
        while let Some(start) = rest.find('{') {
            let Some(length) = rest[start..].find('}') else {
                return Some("A { in the file name has no closing }.".into());
            };
            let part = &rest[start..start + length + 1];
            if !NAME_PARTS.contains(&part) {
                return Some(format!(
                    "{part} isn't something a file name can use. Use {}.",
                    NAME_PARTS.join(", ")
                ));
            }
            rest = &rest[start + length + 1..];
        }
        None
    }

    /// Reads a list of sizes typed as "2000, 400": whole numbers, separated by commas or
    /// spaces, each within `MIN_SIZE..=MAX_SIZE`.
    pub fn parse_sizes(text: &str) -> std::result::Result<Vec<u32>, String> {
        text.split(|c: char| c == ',' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .map(|part| {
                let size = part
                    .trim_end_matches("px")
                    .parse::<u32>()
                    .map_err(|_| format!("'{part}' isn't a whole number of pixels."))?;
                if (MIN_SIZE..=MAX_SIZE).contains(&size) {
                    Ok(size)
                } else {
                    Err(format!(
                        "Sizes must be from {MIN_SIZE} to {MAX_SIZE} pixels."
                    ))
                }
            })
            .collect()
    }
}

/// One file an export writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    /// Which of the export's presets to draw it with.
    pub preset: usize,
    pub size: (u32, u32),
    /// Where to write it, relative to the export folder.
    pub path: PathBuf,
}

/// Every file an export of `photos` with `presets` writes, grouped by photo. No two get
/// the same name.
pub fn plan_outputs(
    photos: &[PathBuf],
    presets: &[&Preset],
    settings: &ExportSettings,
) -> Vec<Vec<Output>> {
    let mut names = ExportNames::default();
    photos
        .iter()
        .map(|photo| {
            let mut outputs = Vec::new();
            for (index, preset) in presets.iter().enumerate() {
                for (n, size) in settings.sizes(preset).into_iter().enumerate() {
                    outputs.push(Output {
                        preset: index,
                        size,
                        path: names.name(settings, photo, preset, size, n > 0),
                    });
                }
            }
            outputs
        })
        .collect()
}

/// Hands out file names from the settings' pattern, adding `-2`, `-3`… when two would
/// otherwise be the same, ignoring case as macOS and Windows do (`ana.jpg` and `ana.png`
/// would both make `ana-navy.png`).
#[derive(Debug, Default)]
pub struct ExportNames {
    used: HashSet<String>,
}

impl ExportNames {
    /// The path, relative to the export folder, for `photo` drawn with `preset` at
    /// `size`. An `extra` size gets `-{size}` added if the pattern doesn't include it.
    pub fn name(
        &mut self,
        settings: &ExportSettings,
        photo: &Path,
        preset: &Preset,
        (width, height): (u32, u32),
        extra: bool,
    ) -> PathBuf {
        let photo_name = photo
            .file_stem()
            .map_or_else(|| "headshot".into(), |s| s.to_string_lossy().into_owned());
        let size = format!("{width}x{height}");
        let mut pattern = settings.name_pattern.clone();
        if extra && !pattern.contains("{size}") {
            pattern.push_str("-{size}");
        }
        let base = file_safe(
            &pattern
                .replace("{photo}", &photo_name)
                .replace("{preset}", &slug(&preset.name))
                .replace("{size}", &size),
        );
        let folder = if settings.folder_per_preset {
            PathBuf::from(file_safe(&preset.name))
        } else {
            PathBuf::new()
        };
        let extension = settings.format.extension();
        let mut path = folder.join(format!("{base}.{extension}"));
        let mut n = 2;
        while !self.used.insert(path.to_string_lossy().to_lowercase()) {
            path = folder.join(format!("{base}-{n}.{extension}"));
            n += 1;
        }
        path
    }
}

/// `name` with the characters Windows or macOS won't allow in a file name replaced by
/// `-`, and without the trailing dots and spaces Windows drops.
fn file_safe(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        "headshot".into()
    } else {
        cleaned.to_owned()
    }
}

/// Writes a finished picture in the settings' format, making its folder if needed.
pub fn save_image(image: &RgbaImage, path: &Path, settings: &ExportSettings) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|source| Error::Write {
            path: dir.to_owned(),
            source,
        })?;
    }
    let encode_err = |source| Error::Encode {
        path: path.to_owned(),
        source,
    };
    match settings.format {
        Format::Png => {
            let bytes = encode_png(image, settings.png_size).map_err(|e| {
                encode_err(image::ImageError::Encoding(
                    image::error::EncodingError::new(ImageFormat::Png.into(), e),
                ))
            })?;
            std::fs::write(path, bytes).map_err(|source| Error::Write {
                path: path.to_owned(),
                source,
            })
        }
        Format::Jpeg => {
            let file = std::fs::File::create(path).map_err(|source| Error::Write {
                path: path.to_owned(),
                source,
            })?;
            let quality = settings.jpeg_quality.clamp(1, 100);
            JpegEncoder::new_with_quality(BufWriter::new(file), quality)
                .encode_image(&flatten(image, settings.jpeg_fill))
                .map_err(encode_err)
        }
    }
}

/// Draws the picture over a solid colour, for formats without transparency.
pub fn flatten(image: &RgbaImage, fill: Color) -> RgbImage {
    RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let pixel = image.get_pixel(x, y);
        let a = f32::from(pixel[3]) / 255.0;
        image::Rgb(std::array::from_fn(|c| {
            (f32::from(pixel[c]) * a + f32::from(fill.0[c]) * (1.0 - a)).round() as u8
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Background, FramingTargets};

    fn preset(name: &str, width: u32, height: u32) -> Preset {
        Preset {
            name: name.into(),
            width,
            height,
            background: Background::Solid {
                color: Color([0, 0, 0]),
            },
            framing: FramingTargets::default(),
            circle: false,
        }
    }

    fn paths(outputs: &[Vec<Output>]) -> Vec<String> {
        outputs
            .iter()
            .flatten()
            .map(|o| o.path.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn default_names_are_photo_and_preset() {
        let navy = preset("Navy circle", 800, 800);
        let photos = [PathBuf::from("/x/ana.jpg")];
        let outputs = plan_outputs(&photos, &[&navy], &ExportSettings::default());
        assert_eq!(paths(&outputs), ["ana-navy-circle.png"]);
        assert_eq!(outputs[0][0].size, (800, 800));
    }

    #[test]
    fn names_never_collide_ignoring_case() {
        let navy = preset("Navy", 1000, 1000);
        let photos = ["/x/ana.jpg", "/y/ana.png", "/z/Ana.jpg"].map(PathBuf::from);
        let names = paths(&plan_outputs(&photos, &[&navy], &ExportSettings::default()));
        assert_eq!(names[0], "ana-navy.png");
        let lower: HashSet<_> = names.iter().map(|n| n.to_lowercase()).collect();
        assert_eq!(lower.len(), 3, "{names:?}");
    }

    #[test]
    fn every_preset_and_size_gets_its_own_file() {
        let (square, wide) = (preset("Square", 1000, 1000), preset("Wide", 1600, 900));
        let settings = ExportSettings {
            extra_sizes: vec![400, 1000],
            ..ExportSettings::default()
        };
        let photos = [PathBuf::from("ana.jpg"), PathBuf::from("ben.jpg")];
        let outputs = plan_outputs(&photos, &[&square, &wide], &settings);

        // Square: 1000 (its own) and 400; the extra 1000 repeats its own size.
        // Wide: 1600x900, 400x225 and 1000x563.
        assert_eq!(outputs.len(), 2);
        let sizes: Vec<_> = outputs[0].iter().map(|o| (o.preset, o.size)).collect();
        assert_eq!(
            sizes,
            [
                (0, (1000, 1000)),
                (0, (400, 400)),
                (1, (1600, 900)),
                (1, (400, 225)),
                (1, (1000, 563)),
            ]
        );
        assert_eq!(
            paths(&outputs[..1]),
            [
                "ana-square.png",
                "ana-square-400x400.png",
                "ana-wide.png",
                "ana-wide-400x225.png",
                "ana-wide-1000x563.png",
            ]
        );
    }

    #[test]
    fn patterns_folders_and_format_shape_the_names() {
        let navy = preset("Navy: Brand/2026", 1000, 1000);
        let settings = ExportSettings {
            format: Format::Jpeg,
            name_pattern: "{size} {photo}".into(),
            folder_per_preset: true,
            extra_sizes: vec![200],
            ..ExportSettings::default()
        };
        let outputs = plan_outputs(&[PathBuf::from("ana.jpg")], &[&navy], &settings);
        // The folder keeps the preset's own name, with the characters files can't
        // have replaced; {size} is already in the pattern, so nothing is added.
        assert_eq!(
            paths(&outputs),
            [
                "Navy- Brand-2026/1000x1000 ana.jpg",
                "Navy- Brand-2026/200x200 ana.jpg"
            ]
        );
    }

    #[test]
    fn name_patterns_must_name_the_photo_and_use_known_parts() {
        let with = |pattern: &str| ExportSettings {
            name_pattern: pattern.into(),
            ..ExportSettings::default()
        };
        assert_eq!(with("{photo}-{preset}").name_problem(), None);
        assert_eq!(with("headshot {photo} {size}").name_problem(), None);
        assert!(with("{preset}").name_problem().is_some());
        assert!(with("").name_problem().is_some());
        let unknown = with("{photo}-{date}").name_problem().unwrap();
        assert!(unknown.contains("{date}"), "{unknown}");
        assert!(with("{photo}-{pre").name_problem().is_some());
    }

    #[test]
    fn sizes_are_read_from_a_typed_list() {
        assert_eq!(
            ExportSettings::parse_sizes("2000, 400 200px"),
            Ok(vec![2000, 400, 200])
        );
        assert_eq!(ExportSettings::parse_sizes("  "), Ok(vec![]));
        assert!(ExportSettings::parse_sizes("2000, big").is_err());
        assert!(ExportSettings::parse_sizes("8").is_err());
        assert!(ExportSettings::parse_sizes("20000").is_err());
    }

    #[test]
    fn settings_round_trip_and_default_when_missing() {
        let dir = std::env::temp_dir().join(format!("headshot-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        assert_eq!(
            ExportSettings::load(&path).unwrap(),
            ExportSettings::default()
        );

        let settings = ExportSettings {
            format: Format::Jpeg,
            jpeg_quality: 75,
            extra_sizes: vec![400],
            also_presets: vec!["Sunrise".into()],
            ..ExportSettings::default()
        };
        settings.save(&path).unwrap();
        assert_eq!(ExportSettings::load(&path).unwrap(), settings);

        // Settings written by an older version, without some fields, still load.
        std::fs::write(&path, r#"{ "export": { "format": "jpeg" } }"#).unwrap();
        let loaded = ExportSettings::load(&path).unwrap();
        assert_eq!(loaded.format, Format::Jpeg);
        assert_eq!(loaded.jpeg_quality, 90);

        std::fs::write(&path, "{ not json").unwrap();
        assert!(ExportSettings::load(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn jpeg_fills_transparency_and_png_keeps_it() {
        let dir = std::env::temp_dir().join(format!("headshot-encode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Left half transparent, right half opaque red.
        let picture = RgbaImage::from_fn(40, 20, |x, _| {
            image::Rgba(if x < 20 {
                [0, 0, 0, 0]
            } else {
                [200, 0, 0, 255]
            })
        });

        let png = dir.join("out/a.png");
        save_image(&picture, &png, &ExportSettings::default()).unwrap();
        let back = image::open(&png).unwrap().into_rgba8();
        assert_eq!(back.get_pixel(5, 10)[3], 0);

        let jpeg = dir.join("out/a.jpg");
        let settings = ExportSettings {
            format: Format::Jpeg,
            jpeg_fill: Color([20, 200, 20]),
            ..ExportSettings::default()
        };
        save_image(&picture, &jpeg, &settings).unwrap();
        assert_eq!(
            image::ImageFormat::from_path(&jpeg).unwrap(),
            ImageFormat::Jpeg
        );
        let back = image::open(&jpeg).unwrap().into_rgb8();
        let (fill, red) = (back.get_pixel(5, 10), back.get_pixel(35, 10));
        assert!(
            fill[1] > 180 && fill[0] < 50,
            "fill shows through: {fill:?}"
        );
        assert!(red[0] > 180 && red[1] < 50, "opaque stays red: {red:?}");

        // Lower quality gives a smaller file.
        let rough = dir.join("out/rough.jpg");
        let noisy = RgbaImage::from_fn(200, 200, |x, y| {
            image::Rgba([
                (x * 7 % 256) as u8,
                (y * 13 % 256) as u8,
                ((x ^ y) % 256) as u8,
                255,
            ])
        });
        save_image(&noisy, &jpeg, &settings).unwrap();
        let low = ExportSettings {
            jpeg_quality: 30,
            ..settings
        };
        save_image(&noisy, &rough, &low).unwrap();
        let size = |p: &Path| std::fs::metadata(p).unwrap().len();
        assert!(size(&rough) < size(&jpeg));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
