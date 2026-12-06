//! What's been set for each photo, kept between runs: its position, touch-ups, colour
//! and whether its face is sharpened.
//! One small file per photo, so the app and the CLI draw it the same way every time.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::preset::{config_dir, write_safely};
use crate::{Adjust, Edit, Error, Nudge, Result};

/// Everything set by hand for one photo. The default is a photo left as it came.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhotoSettings {
    pub nudge: Nudge,
    pub adjust: Adjust,
    pub edits: Vec<Edit>,
    /// Sharpen the face with the face sharpening model (`FaceSharpener`).
    pub sharpen_face: bool,
}

impl PhotoSettings {
    pub fn is_untouched(&self) -> bool {
        *self == Self::default()
    }
}

/// Photo settings saved one file per photo. Like the mask cache, a photo is identified by
/// its path, size and modified time, so a photo that changes starts afresh.
#[derive(Clone, Debug)]
pub struct PhotoStore {
    dir: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct SettingsFile {
    /// For anyone looking in the folder; the file name is what's matched.
    photo: PathBuf,
    #[serde(flatten)]
    settings: PhotoSettings,
}

/// The photos open last time, so they can be opened again.
const LAST_BATCH: &str = "last-batch.json";

impl PhotoStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// `photos` beside the presets file (in `~/Library/Application Support/Headshot-Studio`
    /// on macOS).
    pub fn default_dir() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("photos"))
    }

    /// The saved settings for `photo`, or the defaults.
    pub fn get(&self, photo: &Path) -> PhotoSettings {
        self.file_for(photo)
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice::<SettingsFile>(&bytes).ok())
            .map(|saved| saved.settings)
            .unwrap_or_default()
    }

    /// Saves `settings` for `photo`; the defaults remove its file.
    pub fn put(&self, photo: &Path, settings: &PhotoSettings) -> Result<()> {
        let Some(file) = self.file_for(photo) else {
            return Ok(()); // can't identify an unreadable file; nothing to keep
        };
        if settings.is_untouched() {
            return remove(&file);
        }
        let saved = SettingsFile {
            photo: photo.to_owned(),
            settings: settings.clone(),
        };
        write_safely(&file, &to_json(&saved, &file)?)
    }

    /// The photos that were open last time, leaving out any that have gone.
    pub fn last_batch(&self) -> Vec<PathBuf> {
        std::fs::read(self.dir.join(LAST_BATCH))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<PathBuf>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|path| path.is_file())
            .collect()
    }

    /// Remembers the photos open now.
    pub fn set_last_batch(&self, photos: &[PathBuf]) -> Result<()> {
        let file = self.dir.join(LAST_BATCH);
        write_safely(&file, &to_json(&photos, &file)?)
    }

    fn file_for(&self, photo: &Path) -> Option<PathBuf> {
        let meta = std::fs::metadata(photo).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        let path = std::fs::canonicalize(photo).ok()?;
        // A hash that stays the same between versions of Rust, unlike the standard one,
        // so saved work is always found again.
        let mut hash = Fnv::default();
        hash.write(path.to_string_lossy().as_bytes());
        hash.write(&meta.len().to_le_bytes());
        hash.write(&modified.as_nanos().to_le_bytes());
        Some(self.dir.join(format!("{:016x}.json", hash.0)))
    }
}

fn to_json(value: &impl Serialize, file: &Path) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|error| Error::Write {
        path: file.to_owned(),
        source: std::io::Error::other(error),
    })
}

fn remove(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Error::Write {
            path: file.to_owned(),
            source: error,
        }),
        _ => Ok(()),
    }
}

/// FNV-1a, 64 bits.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Stroke;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("headshot-photo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn settings() -> PhotoSettings {
        PhotoSettings {
            nudge: Nudge {
                x: 0.1,
                y: -0.05,
                zoom: 1.2,
            },
            adjust: Adjust {
                tighten: 0.4,
                soften: 0.2,
                brightness: -0.3,
                warmth: 0.25,
            },
            edits: vec![
                Edit::Erase(Stroke {
                    radius: 5.0,
                    softness: 0.5,
                    points: vec![[1.0, 2.0], [3.5, 4.25]],
                }),
                Edit::RemovePiece { x: 7.0, y: 8.0 },
            ],
            sharpen_face: true,
        }
    }

    #[test]
    fn saved_settings_come_back_until_the_photo_changes() {
        let dir = temp_dir("settings");
        let photo = dir.join("p.jpg");
        std::fs::write(&photo, b"first version").unwrap();
        let store = PhotoStore::new(dir.join("photos"));

        assert!(store.get(&photo).is_untouched());
        store.put(&photo, &settings()).unwrap();
        assert_eq!(store.get(&photo), settings());

        store.put(&photo, &PhotoSettings::default()).unwrap();
        assert!(store.get(&photo).is_untouched());
        let files = std::fs::read_dir(dir.join("photos")).unwrap().count();
        assert_eq!(files, 0, "settings put back to the defaults leave no file");
        store.put(&photo, &settings()).unwrap();

        std::fs::write(&photo, b"a different, longer version").unwrap();
        assert!(
            store.get(&photo).is_untouched(),
            "a changed photo must not get the old settings"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_with_only_some_settings_fills_in_the_rest() {
        let dir = temp_dir("partial");
        let photo = dir.join("p.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        let store = PhotoStore::new(dir.join("photos"));
        store.put(&photo, &settings()).unwrap();
        let file = std::fs::read_dir(dir.join("photos"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        // Only touch-ups, as an older file would have.
        std::fs::write(
            &file,
            br#"{"photo":"p.jpg","edits":[{"tool":"remove_piece","x":1.0,"y":2.0}]}"#,
        )
        .unwrap();
        let read = store.get(&photo);
        assert_eq!(read.nudge, Nudge::default());
        assert_eq!(read.edits, vec![Edit::RemovePiece { x: 1.0, y: 2.0 }]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_last_batch_comes_back_without_photos_that_have_gone() {
        let dir = temp_dir("batch");
        let (kept, gone) = (dir.join("kept.jpg"), dir.join("gone.jpg"));
        std::fs::write(&kept, b"photo").unwrap();
        std::fs::write(&gone, b"photo").unwrap();
        let store = PhotoStore::new(dir.join("photos"));
        assert!(store.last_batch().is_empty());
        store.set_last_batch(&[kept.clone(), gone.clone()]).unwrap();
        std::fs::remove_file(&gone).unwrap();
        assert_eq!(store.last_batch(), vec![kept]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
