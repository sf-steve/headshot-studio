//! Helpers for working through many photos: finding them, naming the outputs, and
//! keeping masks on disk so a photo is only ever segmented once.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use crate::{Error, Mask, Result};

/// File extensions the app can read.
pub const PHOTO_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];

pub fn is_photo(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PHOTO_EXTENSIONS.iter().any(|ok| e.eq_ignore_ascii_case(ok)))
}

/// The photos directly inside `dir` (not in subfolders), sorted by name, hidden files skipped.
pub fn photos_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let io_err = |source| Error::Io {
        path: dir.to_owned(),
        source,
    };
    let mut photos = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io_err)? {
        let path = entry.map_err(io_err)?.path();
        let hidden = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if !hidden && path.is_file() && is_photo(&path) {
            photos.push(path);
        }
    }
    photos.sort();
    Ok(photos)
}

/// "Navy circle" -> "navy-circle", for file names.
pub fn slug(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}

/// Hands out `<photo>-<preset>.png` names, adding `-2`, `-3`… when two photos would
/// otherwise share a name (say `ana.jpg` and `ana.png`).
#[derive(Debug, Default)]
pub struct OutputNames {
    used: HashSet<String>,
}

impl OutputNames {
    pub fn next(&mut self, photo: &Path, preset_name: &str) -> String {
        let stem = photo
            .file_stem()
            .map_or_else(|| "headshot".into(), |s| s.to_string_lossy().into_owned());
        let base = format!("{stem}-{}", slug(preset_name));
        let mut name = format!("{base}.png");
        let mut n = 2;
        while !self.used.insert(name.to_lowercase()) {
            name = format!("{base}-{n}.png");
            n += 1;
        }
        name
    }
}

/// Masks saved as PNGs, keyed by the photo's path, size and modified time, so a changed
/// photo is segmented again but an unchanged one never is. The key also names the model,
/// so switching models never reuses another model's masks.
#[derive(Clone, Debug)]
pub struct MaskCache {
    dir: PathBuf,
    /// The model's file name and size.
    model: String,
}

impl MaskCache {
    /// A cache in `dir` for masks made by the model at `model`.
    pub fn new(dir: PathBuf, model: &Path) -> Self {
        let name = model.file_name().map(|n| n.to_string_lossy().into_owned());
        let size = std::fs::metadata(model).map(|m| m.len()).unwrap_or(0);
        Self {
            dir,
            model: format!("{}:{size}", name.unwrap_or_default()),
        }
    }

    /// `~/Library/Caches/Headshot-Studio/masks` on macOS.
    pub fn default_dir() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "Headshot Studio")
            .map(|dirs| dirs.cache_dir().join("masks"))
    }

    /// The cached mask for `photo`, if there is one and it still matches the file.
    pub fn get(&self, photo: &Path) -> Option<Mask> {
        let file = self.file_for(photo)?;
        image::open(file).ok().map(|image| image.into_luma8())
    }

    pub fn put(&self, photo: &Path, mask: &Mask) -> Result<()> {
        let Some(file) = self.file_for(photo) else {
            return Ok(()); // can't key an unreadable file; nothing to cache
        };
        std::fs::create_dir_all(&self.dir).map_err(|source| Error::Io {
            path: self.dir.clone(),
            source,
        })?;
        mask.save(&file)
            .map_err(|source| Error::Encode { path: file, source })
    }

    fn file_for(&self, photo: &Path) -> Option<PathBuf> {
        let meta = std::fs::metadata(photo).ok()?;
        let mut hasher = DefaultHasher::new();
        self.model.hash(&mut hasher);
        std::fs::canonicalize(photo).ok()?.hash(&mut hasher);
        meta.len().hash(&mut hasher);
        meta.modified().ok()?.hash(&mut hasher);
        Some(self.dir.join(format!("{:016x}.png", hasher.finish())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("headshot-batch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_photos_by_extension_and_skips_the_rest() {
        let dir = temp_dir("find");
        for name in ["b.JPG", "a.png", "c.jpeg", "notes.txt", ".hidden.jpg"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.join("sub.jpg")).unwrap(); // a folder, not a photo

        let names: Vec<_> = photos_in(&dir)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.png", "b.JPG", "c.jpeg"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn output_names_never_collide() {
        let mut names = OutputNames::default();
        let a = names.next(Path::new("/x/ana.jpg"), "Navy circle");
        let b = names.next(Path::new("/y/ana.png"), "Navy circle");
        let c = names.next(Path::new("/z/Ana.jpg"), "Navy circle");
        assert_eq!(a, "ana-navy-circle.png");
        assert_ne!(a, b);
        assert_ne!(b.to_lowercase(), c.to_lowercase());
    }

    #[test]
    fn cached_mask_comes_back_until_the_photo_changes() {
        let dir = temp_dir("cache");
        let photo = dir.join("p.jpg");
        std::fs::write(&photo, b"first version").unwrap();
        let model = dir.join("model.onnx");
        std::fs::write(&model, b"weights").unwrap();
        let cache = MaskCache::new(dir.join("masks"), &model);
        let mask = Mask::from_fn(4, 3, |x, _| image::Luma([x as u8 * 60]));

        assert!(cache.get(&photo).is_none());
        cache.put(&photo, &mask).unwrap();
        assert_eq!(cache.get(&photo).unwrap(), mask);

        std::fs::write(&photo, b"a different, longer version").unwrap();
        assert!(
            cache.get(&photo).is_none(),
            "a changed photo must not reuse its old mask"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn another_model_never_gets_these_masks() {
        let dir = temp_dir("models");
        let photo = dir.join("p.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        let (lite, portrait) = (dir.join("lite.onnx"), dir.join("portrait.onnx"));
        std::fs::write(&lite, b"small").unwrap();
        std::fs::write(&portrait, b"much larger").unwrap();
        let mask = Mask::from_fn(2, 2, |_, _| image::Luma([200]));

        MaskCache::new(dir.join("masks"), &lite)
            .put(&photo, &mask)
            .unwrap();
        assert!(
            MaskCache::new(dir.join("masks"), &lite)
                .get(&photo)
                .is_some(),
            "the same model gets its mask back"
        );
        assert!(
            MaskCache::new(dir.join("masks"), &portrait)
                .get(&photo)
                .is_none(),
            "a different model must segment the photo itself"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
