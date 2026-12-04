//! Sharing presets with colleagues: one zip file holding `presets.json` and the
//! background images those presets use.
//!
//! A shared file comes from someone else, so reading it trusts nothing. Only
//! `presets.json` and the images it names are read, and only from `backgrounds/<name>`
//! with a bare file name. Everything is checked before anything is written, and images
//! are written under names this code chooses, inside the presets' own `backgrounds`
//! folder.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::preset::{BACKGROUNDS, PresetFile, free_file_name, numbered_names, write_safely};
use crate::{Background, Error, Preset, PresetLibrary, Result};

const PRESETS_ENTRY: &str = "presets.json";
/// The most any one file inside a shared file may hold once unpacked.
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PRESETS: usize = 500;
/// Canvas sizes a shared preset may ask for, so a file can't ask for a gigantic canvas.
const SIDES: std::ops::RangeInclusive<u32> = 16..=10_000;

/// Presets read from a shared file and checked, ready to add to a library.
#[derive(Debug)]
pub struct SharedPresets {
    pub presets: Vec<Preset>,
    /// Background images, by their file name inside the shared file.
    images: BTreeMap<String, Vec<u8>>,
}

/// What an import changed, by preset name.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub added: Vec<String>,
    pub replaced: Vec<String>,
}

impl PresetLibrary {
    /// Writes every preset, and the background images they use, into one zip file.
    pub fn export_shared(&self, target: &Path) -> Result<()> {
        let mut presets = self.presets.clone();
        // Entry name -> bytes. Two different images with the same file name get
        // numbered names; the same image used twice is stored once.
        let mut images: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for preset in &mut presets {
            let Background::Pattern { image, .. } = &mut preset.background else {
                continue;
            };
            let source = self.base_dir().join(&*image);
            let bytes = std::fs::read(&source).map_err(|e| Error::Io {
                path: source.clone(),
                source: e,
            })?;
            let file_name = source
                .file_name()
                .map_or_else(|| "background".into(), |n| n.to_string_lossy().into_owned());
            let name = numbered_names(&file_name)
                .find(|name| images.get(name).is_none_or(|existing| *existing == bytes))
                .unwrap_or_default();
            images.insert(name.clone(), bytes);
            *image = PathBuf::from(format!("{BACKGROUNDS}/{name}"));
        }

        let zip_err = |e: zip::result::ZipError| Error::Shared {
            path: target.to_owned(),
            reason: e.to_string(),
        };
        let json = serde_json::to_vec_pretty(&PresetFile { presets }).map_err(|source| {
            Error::Presets {
                path: target.to_owned(),
                source,
            }
        })?;
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let entries = std::iter::once((PRESETS_ENTRY.to_string(), json)).chain(
            images
                .into_iter()
                .map(|(name, bytes)| (format!("{BACKGROUNDS}/{name}"), bytes)),
        );
        for (name, bytes) in entries {
            zip.start_file(name, options).map_err(zip_err)?;
            zip.write_all(&bytes).map_err(|source| Error::Write {
                path: target.to_owned(),
                source,
            })?;
        }
        let bytes = zip.finish().map_err(zip_err)?.into_inner();
        write_safely(target, &bytes)
    }

    /// Adds shared presets. One with the same name as a preset already here (ignoring
    /// case) replaces it in place; the rest go at the end. Images are copied into
    /// `backgrounds`, under a new name if one there differs. The presets file is saved.
    pub fn import_shared(&mut self, shared: SharedPresets) -> Result<ImportSummary> {
        let folder = self.base_dir().join(BACKGROUNDS);
        let mut placed: BTreeMap<String, PathBuf> = BTreeMap::new();
        for (name, bytes) in &shared.images {
            std::fs::create_dir_all(&folder).map_err(|source| Error::Write {
                path: folder.clone(),
                source,
            })?;
            let file = free_file_name(&folder, name, bytes);
            let target = folder.join(&file);
            if !target.exists() {
                std::fs::write(&target, bytes).map_err(|source| Error::Write {
                    path: target.clone(),
                    source,
                })?;
            }
            placed.insert(name.clone(), Path::new(BACKGROUNDS).join(file));
        }

        let mut updated = PresetLibrary {
            path: self.path.clone(),
            presets: self.presets.clone(),
        };
        let mut summary = ImportSummary::default();
        for mut preset in shared.presets {
            if let Background::Pattern { image, .. } = &mut preset.background
                && let Some(path) = entry_file_name(image).and_then(|name| placed.get(name))
            {
                *image = path.clone();
            }
            let existing = updated
                .presets
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(&preset.name));
            match existing {
                Some(index) => {
                    summary.replaced.push(preset.name.clone());
                    updated.presets[index] = preset;
                }
                None => {
                    summary.added.push(preset.name.clone());
                    updated.presets.push(preset);
                }
            }
        }
        updated.save()?;
        self.presets = updated.presets;
        Ok(summary)
    }
}

impl SharedPresets {
    /// Reads and checks a shared file. Nothing is written.
    pub fn read(path: &Path) -> Result<Self> {
        let fail = |reason: String| Error::Shared {
            path: path.to_owned(),
            reason,
        };
        let file = std::fs::File::open(path).map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        })?;
        let mut zip = ZipArchive::new(file)
            .map_err(|e| fail(format!("it isn't a shared presets file ({e})")))?;
        let json = read_entry(&mut zip, PRESETS_ENTRY).map_err(&fail)?;
        let presets = serde_json::from_slice::<PresetFile>(&json)
            .map_err(|e| fail(format!("its presets.json is invalid: {e}")))?
            .presets;
        check_presets(&presets).map_err(&fail)?;

        let mut images = BTreeMap::new();
        for preset in &presets {
            let Background::Pattern { image, .. } = &preset.background else {
                continue;
            };
            let name = entry_file_name(image).ok_or_else(|| {
                fail(format!(
                    "the background of \"{}\" points outside the file ({})",
                    preset.name,
                    image.display()
                ))
            })?;
            if images.contains_key(name) {
                continue;
            }
            let bytes = read_entry(&mut zip, &format!("{BACKGROUNDS}/{name}")).map_err(&fail)?;
            image::load_from_memory(&bytes).map_err(|e| {
                fail(format!(
                    "the background of \"{}\" isn't a readable image ({e})",
                    preset.name
                ))
            })?;
            images.insert(name.to_owned(), bytes);
        }
        Ok(Self { presets, images })
    }

    /// The presets in `library` that importing these would replace, by name.
    pub fn replaces(&self, library: &PresetLibrary) -> Vec<String> {
        library
            .presets
            .iter()
            .filter(|p| {
                self.presets
                    .iter()
                    .any(|s| s.name.eq_ignore_ascii_case(&p.name))
            })
            .map(|p| p.name.clone())
            .collect()
    }
}

/// The bare file name of a background inside a shared file, which must be exactly
/// `backgrounds/<name>`; `None` for anything else, such as `../x.png` or `/etc/x.png`.
fn entry_file_name(image: &Path) -> Option<&str> {
    let text = image.to_str()?;
    let name = text
        .strip_prefix("backgrounds/")
        .or_else(|| text.strip_prefix("backgrounds\\"))?;
    let bare = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.starts_with('.');
    bare.then_some(name)
}

/// Names filled in and unique, and canvas sizes within reason.
fn check_presets(presets: &[Preset]) -> std::result::Result<(), String> {
    if presets.is_empty() {
        return Err("it has no presets".into());
    }
    if presets.len() > MAX_PRESETS {
        return Err(format!("it has more than {MAX_PRESETS} presets"));
    }
    for (i, preset) in presets.iter().enumerate() {
        if preset.name.trim().is_empty() {
            return Err("a preset has no name".into());
        }
        if presets[..i]
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&preset.name))
        {
            return Err(format!("two presets are called \"{}\"", preset.name));
        }
        if !SIDES.contains(&preset.width) || !SIDES.contains(&preset.height) {
            return Err(format!(
                "\"{}\" is {}x{}; sizes must be from {} to {} pixels",
                preset.name,
                preset.width,
                preset.height,
                SIDES.start(),
                SIDES.end()
            ));
        }
    }
    Ok(())
}

/// One file from the zip, refusing anything that unpacks to more than `MAX_ENTRY_BYTES`.
fn read_entry<R: Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
) -> std::result::Result<Vec<u8>, String> {
    let entry = zip
        .by_name(name)
        .map_err(|_| format!("{name} is missing from it"))?;
    let too_large = || format!("{name} in it is too large");
    if entry.size() > MAX_ENTRY_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    entry
        .take(MAX_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{name} in it can't be read: {e}"))?;
    if bytes.len() as u64 > MAX_ENTRY_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Backdrop, Color, PatternFit};

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("headshot-share-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn solid(name: &str, color: [u8; 3]) -> Preset {
        Preset {
            name: name.into(),
            width: 1000,
            height: 1000,
            background: Background::Solid {
                color: Color(color),
            },
            framing: Default::default(),
            circle: false,
        }
    }

    fn png(color: [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb(color))
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    /// A zip with exactly these entries, for files this code would never write.
    fn handmade_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn exported_presets_import_elsewhere_with_their_images() {
        let (a, b) = (temp_dir("from"), temp_dir("to"));
        // The seeded presets include Dots, whose image lives in patterns/.
        let mut mine = PresetLibrary::load_or_seed(&a.join("presets.json")).unwrap();
        std::fs::write(a.join("wall.png"), png([10, 120, 200])).unwrap();
        let wall = mine.import_background(&a.join("wall.png")).unwrap();
        mine.presets.push(Preset {
            background: Background::Pattern {
                image: wall,
                fit: PatternFit::Cover,
            },
            ..solid("Wall", [0, 0, 0])
        });
        let shared = a.join("shared.zip");
        mine.export_shared(&shared).unwrap();

        let mut theirs = PresetLibrary {
            path: b.join("presets.json"),
            presets: vec![solid("Theirs", [1, 2, 3])],
        };
        let incoming = SharedPresets::read(&shared).unwrap();
        assert!(incoming.replaces(&theirs).is_empty());
        let summary = theirs.import_shared(incoming).unwrap();
        assert_eq!(summary.added.len(), mine.presets.len());
        assert!(summary.replaced.is_empty());

        // Saved, and every image background draws from the colleague's own folder.
        let saved = PresetLibrary::load(&b.join("presets.json")).unwrap();
        assert_eq!(saved.presets.len(), 1 + mine.presets.len());
        for preset in &saved.presets {
            if let Background::Pattern { image, .. } = &preset.background {
                assert!(image.starts_with(BACKGROUNDS), "{}", image.display());
                assert!(Backdrop::from_background(&preset.background, &b).is_ok());
            }
        }
        let wall = saved.find("Wall").unwrap();
        let Ok(Backdrop::Pattern { image, .. }) = Backdrop::from_background(&wall.background, &b)
        else {
            panic!("Wall should have an image")
        };
        assert_eq!(image.get_pixel(0, 0).0, [10, 120, 200]);
        std::fs::remove_dir_all(&a).unwrap();
        std::fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn a_preset_with_the_same_name_is_replaced_where_it_stands() {
        let dir = temp_dir("replace");
        let mine = PresetLibrary {
            path: dir.join("mine/presets.json"),
            presets: vec![solid("navy", [0, 0, 200]), solid("Fresh", [9, 9, 9])],
        };
        mine.export_shared(&dir.join("shared.zip")).unwrap();

        let mut theirs = PresetLibrary {
            path: dir.join("theirs/presets.json"),
            presets: vec![solid("Navy", [200, 0, 0]), solid("Other", [5, 5, 5])],
        };
        let incoming = SharedPresets::read(&dir.join("shared.zip")).unwrap();
        assert_eq!(incoming.replaces(&theirs), ["Navy"]);
        let summary = theirs.import_shared(incoming).unwrap();
        assert_eq!(
            summary,
            ImportSummary {
                added: vec!["Fresh".into()],
                replaced: vec!["navy".into()],
            }
        );
        let names: Vec<_> = theirs.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["navy", "Other", "Fresh"]);
        assert_eq!(
            theirs.presets[0].background,
            Background::Solid {
                color: Color([0, 0, 200])
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_imported_image_never_overwrites_a_different_one() {
        let dir = temp_dir("clash");
        let shared = dir.join("shared.zip");
        let json = br#"{ "presets": [ { "name": "Dots", "background":
            { "type": "pattern", "image": "backgrounds/dots.png" } } ] }"#;
        handmade_zip(
            &shared,
            &[
                ("presets.json", json),
                ("backgrounds/dots.png", &png([0, 200, 0])),
            ],
        );
        let mine = dir.join("mine");
        std::fs::create_dir_all(mine.join(BACKGROUNDS)).unwrap();
        std::fs::write(mine.join("backgrounds/dots.png"), png([200, 0, 0])).unwrap();

        let mut library = PresetLibrary {
            path: mine.join("presets.json"),
            presets: Vec::new(),
        };
        library
            .import_shared(SharedPresets::read(&shared).unwrap())
            .unwrap();
        let Background::Pattern { image, .. } = &library.presets[0].background else {
            panic!("expected an image background")
        };
        assert_eq!(image, Path::new("backgrounds/dots-2.png"));
        assert_eq!(
            std::fs::read(mine.join("backgrounds/dots.png")).unwrap(),
            png([200, 0, 0]),
            "the existing image is untouched"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_reaching_outside_or_otherwise_broken_is_refused_before_anything_is_written() {
        let dir = temp_dir("refuse");
        let json = |image: &str| {
            format!(
                r#"{{ "presets": [ {{ "name": "Evil", "background":
                    {{ "type": "pattern", "image": "{image}" }} }} ] }}"#
            )
        };
        let image = png([1, 2, 3]);
        /// The zip's entries: name and contents.
        type Entries = Vec<(String, Vec<u8>)>;
        let cases: Vec<(&str, Entries)> = vec![
            (
                "parent folder",
                vec![
                    ("presets.json".into(), json("../evil.png").into_bytes()),
                    ("../evil.png".into(), image.clone()),
                ],
            ),
            (
                "climbing out of backgrounds",
                vec![
                    (
                        "presets.json".into(),
                        json("backgrounds/../../evil.png").into_bytes(),
                    ),
                    ("backgrounds/../../evil.png".into(), image.clone()),
                ],
            ),
            (
                "absolute path",
                vec![
                    ("presets.json".into(), json("/tmp/evil.png").into_bytes()),
                    ("/tmp/evil.png".into(), image.clone()),
                ],
            ),
            (
                "missing image",
                vec![(
                    "presets.json".into(),
                    json("backgrounds/evil.png").into_bytes(),
                )],
            ),
            (
                "not an image",
                vec![
                    (
                        "presets.json".into(),
                        json("backgrounds/evil.png").into_bytes(),
                    ),
                    ("backgrounds/evil.png".into(), b"MZ not a picture".to_vec()),
                ],
            ),
            (
                "no presets.json",
                vec![("readme.txt".into(), b"hi".to_vec())],
            ),
            (
                "huge canvas",
                vec![(
                    "presets.json".into(),
                    br##"{ "presets": [ { "name": "Big", "width": 100000, "height": 100000,
                        "background": { "type": "solid", "color": "#000" } } ] }"##
                        .to_vec(),
                )],
            ),
            (
                "same name twice",
                vec![(
                    "presets.json".into(),
                    br##"{ "presets": [
                        { "name": "A", "background": { "type": "solid", "color": "#000" } },
                        { "name": "a", "background": { "type": "solid", "color": "#fff" } } ] }"##
                        .to_vec(),
                )],
            ),
        ];
        for (what, entries) in cases {
            let path = dir.join("bad.zip");
            let entries: Vec<(&str, &[u8])> = entries
                .iter()
                .map(|(n, b)| (n.as_str(), b.as_slice()))
                .collect();
            handmade_zip(&path, &entries);
            let error = SharedPresets::read(&path).expect_err(what);
            assert!(matches!(error, Error::Shared { .. }), "{what}: {error}");
        }
        std::fs::write(dir.join("not.zip"), b"just text").unwrap();
        assert!(SharedPresets::read(&dir.join("not.zip")).is_err());

        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!names.iter().any(|n| n.contains("evil")), "{names:?}");
        assert!(!std::env::temp_dir().join("evil.png").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_bare_names_inside_backgrounds_are_accepted() {
        fn ok(s: &str) -> Option<&str> {
            entry_file_name(Path::new(s))
        }
        assert_eq!(ok("backgrounds/brand wall.png"), Some("brand wall.png"));
        for bad in [
            "brand.png",
            "backgrounds/",
            "backgrounds/../x.png",
            "backgrounds/a/b.png",
            "backgrounds/..",
            "backgrounds/.hidden",
            "backgrounds/c:x.png",
            "patterns/dots.png",
            "/backgrounds/x.png",
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }
}
