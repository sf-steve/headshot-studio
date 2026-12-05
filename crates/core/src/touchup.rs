//! Hand touch-ups to a mask: erasing stray hair or background the model kept, restoring
//! something it cut away, and removing a stray piece in one click.
//!
//! Edits are kept as strokes in the photo's own pixel coordinates, not as pixels, so
//! they apply the same to the full-size mask and to the reduced copies the app previews
//! with, and undo is just replaying a shorter list.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::preset::{config_dir, write_safely};
use crate::{Error, Mask, Result};

/// One touch-up, in the photo's own pixel coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum Edit {
    /// Paints the mask out: what's under the brush becomes background.
    Erase(Stroke),
    /// Paints the mask back in: what's under the brush becomes part of the person.
    Restore(Stroke),
    /// Clears the separate piece of the mask nearest this point.
    RemovePiece { x: f32, y: f32 },
}

/// A brush stroke: a line through `points`, `radius` pixels either side.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    pub radius: f32,
    /// 0 is a hard edge; 1 fades all the way from the centre to the rim.
    pub softness: f32,
    pub points: Vec<[f32; 2]>,
}

/// What `remove_piece` found under the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    Removed,
    /// The point is on the person (most of the mask), which is left alone: erase with the
    /// brush instead.
    Person,
    /// Nothing near the point to remove.
    Nothing,
}

/// Mask values above this count as part of a piece.
const PIECE_THRESHOLD: u8 = 32;
/// How far from the click to look for a piece, in photo pixels.
const PIECE_REACH: f32 = 12.0;
/// How many pixels of faint edge around a removed piece go with it.
const PIECE_HALO: u32 = 2;

/// Applies `edits` in order to `mask`, a copy of the photo's mask scaled by `factor`
/// (1.0 for full size).
pub fn apply_edits(mask: &mut Mask, edits: &[Edit], factor: f32) {
    for edit in edits {
        edit.apply(mask, factor);
    }
}

impl Edit {
    /// Applies this edit to `mask`, a copy of the photo's mask scaled by `factor`.
    pub fn apply(&self, mask: &mut Mask, factor: f32) {
        match self {
            Self::Erase(stroke) => paint(mask, stroke, factor, |m, s| m * (1.0 - s)),
            Self::Restore(stroke) => paint(mask, stroke, factor, |m, s| m + (255.0 - m) * s),
            Self::RemovePiece { x, y } => {
                remove_piece(mask, (*x, *y), factor);
            }
        }
    }
}

/// How strongly the brush covers a point `distance` from its centre line.
fn coverage(distance: f32, radius: f32, softness: f32) -> f32 {
    let hard = radius * (1.0 - softness.clamp(0.0, 1.0));
    if distance <= hard {
        1.0
    } else if distance >= radius {
        0.0
    } else {
        // Smooth fall-off from the hard core to the rim.
        let t = (radius - distance) / (radius - hard);
        t * t * (3.0 - 2.0 * t)
    }
}

/// Distance from `p` to the segment from `a` to `b`.
fn distance_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (cx, cy) = (a[0] + t * dx - p[0], a[1] + t * dy - p[1]);
    (cx * cx + cy * cy).sqrt()
}

/// Runs the brush along the stroke. Each pixel takes the strongest coverage of any part
/// of the stroke (so going over the same place twice in one stroke doesn't double up),
/// then `change(value, coverage)` gives its new value.
fn paint(mask: &mut Mask, stroke: &Stroke, factor: f32, change: impl Fn(f32, f32) -> f32) {
    let (width, height) = mask.dimensions();
    if stroke.points.is_empty() || width == 0 || height == 0 {
        return;
    }
    // At least half a pixel, so a tiny brush on a small preview still shows.
    let radius = (stroke.radius * factor).max(0.5);
    let points: Vec<[f32; 2]> = stroke
        .points
        .iter()
        .map(|[x, y]| [x * factor, y * factor])
        .collect();

    // The pixels the stroke can reach, and how strongly it covers each.
    let min = |i: usize| points.iter().map(|p| p[i]).fold(f32::INFINITY, f32::min);
    let max = |i: usize| {
        points
            .iter()
            .map(|p| p[i])
            .fold(f32::NEG_INFINITY, f32::max)
    };
    let clamp = |v: f32, limit: u32| (v.floor().max(0.0) as u32).min(limit);
    let (x0, y0) = (
        clamp(min(0) - radius, width),
        clamp(min(1) - radius, height),
    );
    let (x1, y1) = (
        clamp(max(0) + radius + 1.0, width),
        clamp(max(1) + radius + 1.0, height),
    );
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let area_width = (x1 - x0) as usize;
    let mut strength = vec![0.0f32; area_width * (y1 - y0) as usize];
    let segments: Vec<([f32; 2], [f32; 2])> = if points.len() == 1 {
        vec![(points[0], points[0])]
    } else {
        points.windows(2).map(|pair| (pair[0], pair[1])).collect()
    };
    for (a, b) in segments {
        let sx0 = clamp(a[0].min(b[0]) - radius, width).max(x0);
        let sy0 = clamp(a[1].min(b[1]) - radius, height).max(y0);
        let sx1 = clamp(a[0].max(b[0]) + radius + 1.0, width).min(x1);
        let sy1 = clamp(a[1].max(b[1]) + radius + 1.0, height).min(y1);
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let centre = [x as f32 + 0.5, y as f32 + 0.5];
                let s = coverage(distance_to_segment(centre, a, b), radius, stroke.softness);
                let cell = &mut strength[(y - y0) as usize * area_width + (x - x0) as usize];
                *cell = cell.max(s);
            }
        }
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let s = strength[(y - y0) as usize * area_width + (x - x0) as usize];
            if s > 0.0 {
                let pixel = mask.get_pixel_mut(x, y);
                let value = change(f32::from(pixel[0]), s);
                pixel[0] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Clears the separate piece of `mask` nearest `point` (photo pixels; the mask is the
/// photo scaled by `factor`), along with its faint edge. The person, which is most of the
/// mask, is never removed this way.
pub fn remove_piece(mask: &mut Mask, point: (f32, f32), factor: f32) -> Piece {
    let (width, height) = mask.dimensions();
    let Some(start) = nearest_solid(mask, point, factor) else {
        return Piece::Nothing;
    };
    let index = |x: u32, y: u32| (y * width + x) as usize;
    let solid = |value: u8| value > PIECE_THRESHOLD;

    // The piece: every solid pixel connected to the start, corners included.
    let mut in_piece = vec![false; (width * height) as usize];
    let mut piece = vec![start];
    in_piece[index(start.0, start.1)] = true;
    let mut next = 0;
    while let Some(&(x, y)) = piece.get(next) {
        next += 1;
        for (nx, ny) in neighbours(x, y, width, height) {
            if !in_piece[index(nx, ny)] && solid(mask.get_pixel(nx, ny)[0]) {
                in_piece[index(nx, ny)] = true;
                piece.push((nx, ny));
            }
        }
    }
    let solid_total = mask.pixels().filter(|p| solid(p[0])).count();
    if piece.len() * 2 > solid_total {
        return Piece::Person;
    }

    // Its faint edge: pixels below the threshold within a couple of steps of it.
    let mut edge: VecDeque<((u32, u32), u32)> = piece.iter().map(|&p| (p, 0)).collect();
    while let Some(((x, y), steps)) = edge.pop_front() {
        mask.get_pixel_mut(x, y)[0] = 0;
        if steps == PIECE_HALO {
            continue;
        }
        for (nx, ny) in neighbours(x, y, width, height) {
            let value = mask.get_pixel(nx, ny)[0];
            if !in_piece[index(nx, ny)] && value > 0 && !solid(value) {
                in_piece[index(nx, ny)] = true;
                edge.push_back(((nx, ny), steps + 1));
            }
        }
    }
    Piece::Removed
}

/// The solid mask pixel nearest `point`, within reach.
fn nearest_solid(mask: &Mask, (x, y): (f32, f32), factor: f32) -> Option<(u32, u32)> {
    let (width, height) = mask.dimensions();
    let (cx, cy) = (x * factor, y * factor);
    let reach = (PIECE_REACH * factor).max(2.0);
    let clamp = |v: f32, limit: u32| (v.floor().max(0.0) as u32).min(limit);
    let mut best: Option<((u32, u32), f32)> = None;
    for py in clamp(cy - reach, height)..clamp(cy + reach + 1.0, height) {
        for px in clamp(cx - reach, width)..clamp(cx + reach + 1.0, width) {
            if mask.get_pixel(px, py)[0] <= PIECE_THRESHOLD {
                continue;
            }
            let (dx, dy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
            let distance = (dx * dx + dy * dy).sqrt();
            if distance <= reach && best.is_none_or(|(_, d)| distance < d) {
                best = Some(((px, py), distance));
            }
        }
    }
    best.map(|(pixel, _)| pixel)
}

/// The up to eight pixels around (x, y).
fn neighbours(x: u32, y: u32, width: u32, height: u32) -> impl Iterator<Item = (u32, u32)> {
    (-1i64..=1)
        .flat_map(|dy| (-1i64..=1).map(move |dx| (dx, dy)))
        .filter(|&d| d != (0, 0))
        .filter_map(move |(dx, dy)| {
            let (nx, ny) = (i64::from(x) + dx, i64::from(y) + dy);
            (nx >= 0 && ny >= 0 && nx < i64::from(width) && ny < i64::from(height))
                .then_some((nx as u32, ny as u32))
        })
}

/// Touch-ups saved per photo, one small file each. Like the mask cache, a photo is
/// identified by its path, size and modified time, so a photo that changes starts clean.
#[derive(Clone, Debug)]
pub struct TouchUpStore {
    dir: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct TouchUpFile {
    /// For anyone looking in the folder; the file name is what's matched.
    photo: PathBuf,
    edits: Vec<Edit>,
}

impl TouchUpStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// `touchups` beside the presets file (in `~/Library/Application Support/Headshot-Studio`
    /// on macOS).
    pub fn default_dir() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("touchups"))
    }

    /// The saved touch-ups for `photo`, or none.
    pub fn get(&self, photo: &Path) -> Vec<Edit> {
        self.file_for(photo)
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice::<TouchUpFile>(&bytes).ok())
            .map(|saved| saved.edits)
            .unwrap_or_default()
    }

    /// Saves `edits` for `photo`; none removes the file.
    pub fn put(&self, photo: &Path, edits: &[Edit]) -> Result<()> {
        let Some(file) = self.file_for(photo) else {
            return Ok(()); // can't identify an unreadable file; nothing to keep
        };
        if edits.is_empty() {
            return match std::fs::remove_file(&file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Error::Write {
                    path: file,
                    source: error,
                }),
                _ => Ok(()),
            };
        }
        let saved = TouchUpFile {
            photo: photo.to_owned(),
            edits: edits.to_vec(),
        };
        let json = serde_json::to_vec(&saved).map_err(|error| Error::Write {
            path: file.clone(),
            source: std::io::Error::other(error),
        })?;
        write_safely(&file, &json)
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
    use image::Luma;

    fn full(width: u32, height: u32) -> Mask {
        Mask::from_pixel(width, height, Luma([255]))
    }

    fn line(radius: f32, softness: f32, points: &[[f32; 2]]) -> Stroke {
        Stroke {
            radius,
            softness,
            points: points.to_vec(),
        }
    }

    fn value(mask: &Mask, x: u32, y: u32) -> u8 {
        mask.get_pixel(x, y)[0]
    }

    #[test]
    fn erasing_lowers_the_mask_only_inside_the_brush() {
        let mut mask = full(100, 100);
        Edit::Erase(line(10.0, 0.0, &[[20.0, 50.0], [80.0, 50.0]])).apply(&mut mask, 1.0);
        assert_eq!(value(&mask, 50, 50), 0, "on the line");
        assert_eq!(value(&mask, 20, 55), 0, "inside the radius at the start");
        assert_eq!(value(&mask, 50, 70), 255, "beyond the radius");
        assert_eq!(value(&mask, 5, 50), 255, "past the end");
        let erased = mask.pixels().filter(|p| p[0] < 128).count() as f32;
        // A 60 x 20 band with round ends: about 1,514 pixels.
        let expected = 60.0 * 20.0 + std::f32::consts::PI * 100.0;
        assert!((erased - expected).abs() < expected * 0.05, "{erased}");
    }

    #[test]
    fn restoring_raises_the_mask() {
        let mut mask = Mask::new(60, 60);
        Edit::Restore(line(8.0, 0.0, &[[30.0, 30.0]])).apply(&mut mask, 1.0);
        assert_eq!(value(&mask, 30, 30), 255);
        assert_eq!(value(&mask, 30, 50), 0);
    }

    #[test]
    fn a_soft_brush_fades_towards_its_rim() {
        let mut mask = full(100, 20);
        Edit::Erase(line(40.0, 1.0, &[[50.0, 10.0]])).apply(&mut mask, 1.0);
        let along: Vec<u8> = [50, 60, 70, 80, 95].map(|x| value(&mask, x, 10)).to_vec();
        assert!(along[0] < 10, "the centre is erased: {along:?}");
        assert!(
            along.windows(2).all(|pair| pair[0] < pair[1]),
            "fading out: {along:?}"
        );
        assert_eq!(along[4], 255, "untouched past the rim");
    }

    #[test]
    fn going_over_the_same_place_in_one_stroke_does_not_double_up() {
        let mut once = full(60, 20);
        let mut twice = full(60, 20);
        Edit::Erase(line(10.0, 1.0, &[[20.0, 10.0], [40.0, 10.0]])).apply(&mut once, 1.0);
        let back_and_forth = [[20.0, 10.0], [40.0, 10.0], [20.0, 10.0]];
        Edit::Erase(line(10.0, 1.0, &back_and_forth)).apply(&mut twice, 1.0);
        assert_eq!(once, twice);
    }

    /// A person (a big disc) and a small blob of background the model kept beside it.
    fn person_and_blob() -> Mask {
        Mask::from_fn(200, 200, |x, y| {
            let (x, y) = (x as f32, y as f32);
            let person = (x - 80.0).powi(2) + (y - 120.0).powi(2) < 60.0f32.powi(2);
            let blob = (x - 170.0).powi(2) + (y - 30.0).powi(2) < 10.0f32.powi(2);
            // A faint edge just outside the blob, as the model leaves.
            let blob_edge = (x - 170.0).powi(2) + (y - 30.0).powi(2) < 11.5f32.powi(2);
            Luma([if person || blob {
                255
            } else if blob_edge {
                20
            } else {
                0
            }])
        })
    }

    #[test]
    fn removing_a_piece_clears_that_island_and_nothing_else() {
        let before = person_and_blob();
        let mut mask = before.clone();
        // A click just off the blob still finds it.
        assert_eq!(remove_piece(&mut mask, (178.0, 41.0), 1.0), Piece::Removed);
        assert!(
            mask.enumerate_pixels()
                .filter(|(x, _, _)| *x > 150)
                .all(|(_, _, p)| p[0] == 0),
            "the blob and its faint edge are gone"
        );
        let unchanged = mask
            .enumerate_pixels()
            .filter(|(x, _, _)| *x < 145)
            .all(|(x, y, p)| p[0] == value(&before, x, y));
        assert!(unchanged, "the person is untouched");
    }

    #[test]
    fn the_person_and_empty_background_are_not_removed() {
        let before = person_and_blob();
        let mut mask = before.clone();
        assert_eq!(remove_piece(&mut mask, (80.0, 120.0), 1.0), Piece::Person);
        assert_eq!(remove_piece(&mut mask, (100.0, 20.0), 1.0), Piece::Nothing);
        assert_eq!(mask, before);
    }

    #[test]
    fn edits_replay_the_same_at_different_mask_sizes() {
        let edits = [
            Edit::Erase(line(12.0, 0.3, &[[40.0, 60.0], [120.0, 100.0]])),
            Edit::Restore(line(6.0, 0.0, &[[80.0, 80.0]])),
            Edit::RemovePiece { x: 170.0, y: 30.0 },
        ];
        let original = person_and_blob();
        let mut large = original.clone();
        apply_edits(&mut large, &edits, 1.0);

        let half = image::imageops::resize(&original, 100, 100, image::imageops::Triangle);
        let mut small = half.clone();
        apply_edits(&mut small, &edits, 0.5);
        let scaled_down = image::imageops::resize(&large, 100, 100, image::imageops::Triangle);

        // Away from edges the two agree; overall they differ by very little.
        let total: u64 = small
            .pixels()
            .zip(scaled_down.pixels())
            .map(|(a, b)| u64::from(a[0].abs_diff(b[0])))
            .sum();
        let mean = total as f64 / (100.0 * 100.0);
        assert!(mean < 3.0, "mean difference {mean}");
        assert!(
            value(&small, 85, 15) == 0,
            "the blob is gone at half size too"
        );
        assert!(small != half, "the edits changed the small mask");
    }

    #[test]
    fn saved_touch_ups_come_back_until_the_photo_changes() {
        let dir = std::env::temp_dir().join(format!("headshot-touchups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("p.jpg");
        std::fs::write(&photo, b"first version").unwrap();
        let store = TouchUpStore::new(dir.join("touchups"));
        let edits = vec![
            Edit::Erase(line(5.0, 0.5, &[[1.0, 2.0], [3.5, 4.25]])),
            Edit::RemovePiece { x: 7.0, y: 8.0 },
        ];

        assert!(store.get(&photo).is_empty());
        store.put(&photo, &edits).unwrap();
        assert_eq!(store.get(&photo), edits);

        store.put(&photo, &[]).unwrap();
        assert!(store.get(&photo).is_empty(), "clearing removes them");
        store.put(&photo, &edits).unwrap();

        std::fs::write(&photo, b"a different, longer version").unwrap();
        assert!(
            store.get(&photo).is_empty(),
            "a changed photo must not get the old touch-ups"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
