//! Works out where the person is from their mask, then where to put them on the canvas.

use std::collections::VecDeque;

use image::imageops::{self, FilterType};

use crate::{Face, FramingTargets, Mask};

/// Masks are measured at this size (long edge); plenty for framing and much faster.
const WORKING_SIZE: u32 = 512;
/// Alpha at or above this counts as person.
const THRESHOLD: u8 = 128;

/// Typical head width (hair included) per head height, used to turn the preset's head
/// size into a width target when scaling by width. The median over the five solo
/// milestone 2 test photos; they ranged from 0.80 to 1.00.
const HEAD_WIDTH_PER_HEIGHT: f32 = 0.93;

/// Head height (top of the hair to the neck) per eye-to-mouth distance: the mean over the
/// eight milestone 20 test photos with a clear neck, which ranged from 2.77 to 3.24 (the
/// eye distance and the face's box varied about twice as much).
const HEAD_PER_EYE_TO_MOUTH: f32 = 3.06;
/// Eye-to-mouth over eye distance for a believable face; it was 0.83 to 1.03 on the test
/// photos, and 0.65 for a face cut off by the photo's edge.
const FACE_SHAPE: std::ops::RangeInclusive<f32> = 0.7..=1.4;

/// A body that falls short of the canvas bottom by at most this share of the canvas height
/// is moved down to meet it, keeping the head at the preset's size. Any shorter and the
/// person is enlarged instead, which keeps the top margin: moving a tightly cropped photo
/// down left a small head at the foot of an empty canvas.
const MAX_DROP: f32 = 0.08;
/// The most the person is enlarged past the preset's head size to fill the canvas.
const MAX_ENLARGE: f32 = 2.0;
/// The furthest the head is moved off centre, as a share of the canvas width, to keep a
/// cut edge of the photo off the canvas.
const MAX_ASIDE: f32 = 0.12;

/// Measurements of the main subject, in the mask's own pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Subject {
    /// First row of the head.
    pub top: f32,
    /// Just below the subject's last row. In a headshot this is always a cut: the photo's
    /// edge, or a table or desk in front of the person.
    pub bottom: f32,
    /// Horizontal centre of the head.
    pub head_centre_x: f32,
    /// Widest row of the head, hair included.
    pub head_width: f32,
    /// Row of the narrowest point of the neck, if a neck was found.
    pub neck: Option<f32>,
    /// The head touches the top of the photo, so its real top is unknown.
    pub touches_top: bool,
    /// The subject reaches the photo's left edge.
    pub touches_left: bool,
    /// The subject reaches the photo's right edge.
    pub touches_right: bool,
    /// The head band looks like more than one head side by side.
    pub several_people: bool,
    /// The mask's size.
    pub width: f32,
    pub height: f32,
    /// The person's face, if one was found (see `with_face`).
    pub face: Option<FaceSize>,
}

/// The measurements of a face that framing uses, in the mask's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceSize {
    /// From between the eyes to the middle of the mouth.
    pub eye_to_mouth: f32,
    /// Row of the middle of the face, between the eyes and the mouth.
    pub centre_y: f32,
}

impl Subject {
    /// Top of the head to the neck, as the mask shows it.
    pub fn head_height(&self) -> Option<f32> {
        self.neck.map(|neck| neck - self.top)
    }

    /// Top of the head to the neck, estimated from the face.
    pub fn head_height_from_face(&self) -> Option<f32> {
        self.face
            .map(|face| face.eye_to_mouth * HEAD_PER_EYE_TO_MOUTH)
    }

    /// Adds the best of `faces` (found in the photo, best first) that is believable and in
    /// this subject's head, so framing sizes the head by the face. A face elsewhere (another
    /// person, a picture on the wall) or cut off by the photo's edge is ignored.
    pub fn with_face(mut self, faces: &[Face], photo_width: u32) -> Self {
        let to_mask = self.width / photo_width.max(1) as f32;
        self.face = self.pick_face(faces, photo_width).map(|face| FaceSize {
            eye_to_mouth: face.eye_to_mouth() * to_mask,
            centre_y: face.centre()[1] * to_mask,
        });
        self
    }

    /// The best of `faces` (found in a photo `photo_width` wide, best first) that is
    /// believable and in this subject's head: all five points inside the photo, a
    /// face's proportions, and its middle within the head.
    pub fn pick_face<'a>(&self, faces: &'a [Face], photo_width: u32) -> Option<&'a Face> {
        let to_mask = self.width / photo_width.max(1) as f32;
        let (photo_w, photo_h) = (self.width / to_mask, self.height / to_mask);
        // Without a neck the head's extent is a guess, so allow the upper part of the person.
        let head_bottom = self
            .neck
            .unwrap_or(self.top + 0.6 * (self.bottom - self.top));
        let half_width = self.head_width / 2.0;
        faces.iter().find(|face| {
            let all_inside = face
                .points
                .iter()
                .all(|&[x, y]| (0.0..photo_w).contains(&x) && (0.0..photo_h).contains(&y));
            let shape = face.eye_to_mouth() / face.eye_distance().max(f32::EPSILON);
            let [x, y] = face.centre().map(|v| v * to_mask);
            all_inside
                && FACE_SHAPE.contains(&shape)
                && (x - self.head_centre_x).abs() <= half_width
                && (self.top..=head_bottom).contains(&y)
        })
    }
}

/// Measures the largest connected region of the mask. `None` if the mask is empty.
pub fn analyse(mask: &Mask) -> Option<Subject> {
    let (full_w, full_h) = mask.dimensions();
    let factor = (full_w.max(full_h) as f32 / WORKING_SIZE as f32).max(1.0);
    let (w, h) = (
        ((full_w as f32 / factor).round() as u32).max(1),
        ((full_h as f32 / factor).round() as u32).max(1),
    );
    let small = if factor > 1.0 {
        imageops::resize(mask, w, h, FilterType::Triangle)
    } else {
        mask.clone()
    };
    let inside = largest_region(&small)?;
    let (w, h) = (w as usize, h as usize);
    let (fx, fy) = (full_w as f32 / w as f32, full_h as f32 / h as f32);

    // Per-row pixel counts and horizontal sums.
    let mut count = vec![0usize; h];
    let mut sum_x = vec![0usize; h];
    let (mut touches_left, mut touches_right) = (false, false);
    for y in 0..h {
        for x in 0..w {
            if inside[y * w + x] {
                count[y] += 1;
                sum_x[y] += x;
                touches_left |= x == 0;
                touches_right |= x == w - 1;
            }
        }
    }

    let min_run = (w / 200).max(2);
    let top = count.iter().position(|&c| c >= min_run)?;
    let bottom = count.iter().rposition(|&c| c > 0)?;
    let smooth = smoothed(&count, 2);

    let neck = find_neck(&smooth, top, bottom);
    let head_end = neck
        .unwrap_or_else(|| mid_head_guess(&smooth, top, bottom))
        .max(top + 1);

    let head_width = smooth[top..head_end].iter().copied().fold(0.0, f32::max);
    let (pixels, sum): (usize, usize) =
        (top..head_end).fold((0, 0), |(p, s), y| (p + count[y], s + sum_x[y]));
    let head_centre_x = if pixels > 0 {
        sum as f32 / pixels as f32
    } else {
        w as f32 / 2.0
    };

    let several_people = looks_like_several_heads(&inside, w, top, head_end, head_width);

    Some(Subject {
        top: top as f32 * fy,
        bottom: (bottom + 1) as f32 * fy,
        head_centre_x: (head_centre_x + 0.5) * fx,
        head_width: head_width * fx,
        neck: neck.map(|n| n as f32 * fy),
        touches_top: top <= 1,
        touches_left,
        touches_right,
        several_people,
        width: full_w as f32,
        height: full_h as f32,
        face: None,
    })
}

/// Pixels of the largest 8-connected region above the threshold, row-major.
fn largest_region(mask: &Mask) -> Option<Vec<bool>> {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    let solid: Vec<bool> = mask.pixels().map(|p| p[0] >= THRESHOLD).collect();
    let mut label = vec![0u32; w * h];
    let mut best = (0u32, 0usize); // (label, size)
    let mut next = 0u32;
    let mut queue = VecDeque::new();

    for start in 0..w * h {
        if !solid[start] || label[start] != 0 {
            continue;
        }
        next += 1;
        label[start] = next;
        queue.push_back(start);
        let mut size = 0;
        while let Some(i) = queue.pop_front() {
            size += 1;
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    let n = ny as usize * w + nx as usize;
                    if solid[n] && label[n] == 0 {
                        label[n] = next;
                        queue.push_back(n);
                    }
                }
            }
        }
        if size > best.1 {
            best = (next, size);
        }
    }

    (best.1 > 0).then(|| label.iter().map(|&l| l == best.0).collect())
}

fn smoothed(values: &[usize], radius: usize) -> Vec<f32> {
    (0..values.len())
        .map(|i| {
            let start = i.saturating_sub(radius);
            let end = (i + radius + 1).min(values.len());
            values[start..end].iter().sum::<usize>() as f32 / (end - start) as f32
        })
        .collect()
}

/// Scans down from the top of the head. The head widens, narrows into the neck, then
/// the shoulders widen past the head. The neck is the narrowest row in between.
/// Returns `None` when there is no clear neck (no shoulders in view, a high collar,
/// long hair over the shoulders).
fn find_neck(width: &[f32], top: usize, bottom: usize) -> Option<usize> {
    // The neck should be in the upper part of the subject (the shoulders confirming
    // it may come later, so this limits the neck, not the scan).
    let limit = top + (bottom - top) * 7 / 10;
    let mut head_max = 0.0f32;
    let mut narrowing = false;
    let mut neck = (f32::MAX, top);

    for (y, &w) in width.iter().enumerate().take(bottom + 1).skip(top) {
        if !narrowing && y > limit {
            break;
        }
        if !narrowing {
            if w >= head_max {
                head_max = w;
            } else if w < 0.9 * head_max {
                narrowing = true;
                neck = (w, y);
            }
            continue;
        }
        if w < neck.0 {
            neck = (w, y);
        }
        if w > head_max {
            // Real necks measured 72-78% of the head's widest row (collars, ears and
            // hair all widen the silhouette); a dip at the temples is under 10%.
            if neck.0 <= 0.85 * head_max {
                // A real dip, now widening into shoulders.
                return (neck.1 <= limit).then_some(neck.1);
            }
            // Only a shallow dip (an ear, a hair parting): still the head.
            narrowing = false;
            head_max = w;
            neck = (f32::MAX, y);
        }
    }
    None
}

/// Without a neck (long hair over the shoulders, a high collar), guess roughly where the
/// widest part of the head is: the first row whose distance from the top reaches
/// `MID_HEAD_DEPTH` times its own width. On photos with a neck, the head's widest row
/// sat at 0.6-0.73 of its width below the top.
fn mid_head_guess(width: &[f32], top: usize, bottom: usize) -> usize {
    const MID_HEAD_DEPTH: f32 = 0.65;
    (top..=bottom)
        .find(|&y| (y - top) as f32 >= MID_HEAD_DEPTH * width[y])
        .unwrap_or(bottom)
}

/// True when many head rows contain two or more sizeable separate runs of pixels.
fn looks_like_several_heads(
    inside: &[bool],
    w: usize,
    top: usize,
    end: usize,
    head_width: f32,
) -> bool {
    let min_run = (head_width * 0.15).max(2.0) as usize;
    let rows = end - top;
    let split_rows = (top..end)
        .filter(|&y| {
            let row = &inside[y * w..(y + 1) * w];
            let mut runs = 0;
            let mut length = 0;
            for &pixel in row.iter().chain(std::iter::once(&false)) {
                if pixel {
                    length += 1;
                } else {
                    if length >= min_run {
                        runs += 1;
                    }
                    length = 0;
                }
            }
            runs >= 2
        })
        .count();
    rows > 0 && split_rows * 3 > rows
}

/// Maps photo pixels to canvas pixels: `canvas = photo * scale + offset`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub scale: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// The user's adjustment on top of automatic framing.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Nudge {
    /// Shift as a fraction of the canvas width (positive moves right).
    pub x: f32,
    /// Shift as a fraction of the canvas height (positive moves down).
    pub y: f32,
    /// Size multiplier, about the top centre of the head.
    pub zoom: f32,
}

impl Default for Nudge {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

/// Which measurement sets the scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleBy {
    /// Top of the head to the neck. Unaffected by hair width.
    HeadHeight,
    /// Widest part of the head, hair included.
    HeadWidth,
}

/// Something about a photo the user should check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// The top of the head is cut off in the photo.
    TopCropped,
    /// No face or neck found; the head size is a guess.
    NoNeck,
    /// The requested scaling method wasn't possible; another was used.
    FellBack,
    /// More than one person seems to be in the head area.
    SeveralPeople,
    /// The person was moved down so their body reaches the canvas bottom.
    MovedDown,
    /// The person was made larger than the target so the photo fills the canvas height.
    Enlarged,
    /// The head was moved off centre to keep a cut edge of the photo off the canvas.
    MovedAside,
    /// A cut through the person (a photo edge, or the bottom of the body) lands inside
    /// the canvas.
    EdgeShows,
}

impl Note {
    /// A short explanation for the user.
    pub fn message(self) -> &'static str {
        match self {
            Self::TopCropped => "The top of the head is cut off in the photo.",
            Self::NoNeck => {
                "Couldn't find the neck, so the size is estimated from the head's width."
            }
            Self::FellBack => "Sized by head width instead of head height.",
            Self::SeveralPeople => "There seems to be more than one person.",
            Self::MovedDown => "Moved down so the body reaches the bottom edge.",
            Self::Enlarged => "Enlarged so the photo's cut edges don't show.",
            Self::MovedAside => "Moved off centre so the photo's cut edges don't show.",
            Self::EdgeShows => "A cut-off edge of the photo or the person shows on the canvas.",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Framing {
    pub placement: Placement,
    pub scaled_by: ScaleBy,
    /// The head height came from the face rather than the mask's neck.
    pub by_face: bool,
    pub notes: Vec<Note>,
    /// Canvas point that zooming keeps still: the top centre of the head.
    anchor: (f32, f32),
}

impl Framing {
    /// The automatic placement with the user's nudge applied.
    pub fn nudged(&self, nudge: Nudge, canvas_width: u32, canvas_height: u32) -> Placement {
        let p = self.placement;
        let (ax, ay) = self.anchor;
        let scale = p.scale * nudge.zoom;
        Placement {
            scale,
            offset_x: ax - (ax - p.offset_x) * nudge.zoom + nudge.x * canvas_width as f32,
            offset_y: ay - (ay - p.offset_y) * nudge.zoom + nudge.y * canvas_height as f32,
        }
    }

    /// The notes for a (possibly nudged) placement: a nudge can reveal a photo edge
    /// that automatic framing kept hidden, or hide one again.
    pub fn notes_for(
        &self,
        subject: &Subject,
        placement: Placement,
        canvas_width: u32,
        canvas_height: u32,
    ) -> Vec<Note> {
        let mut notes: Vec<Note> = self
            .notes
            .iter()
            .copied()
            .filter(|n| *n != Note::EdgeShows)
            .collect();
        if edge_shows(subject, placement, canvas_width, canvas_height) {
            notes.push(Note::EdgeShows);
        }
        notes
    }
}

/// Whether an edge of the photo that cuts through the person lands inside the canvas,
/// leaving a hard line with background beyond it.
fn edge_shows(subject: &Subject, p: Placement, canvas_width: u32, canvas_height: u32) -> bool {
    const SLACK: f32 = 0.5;
    let (cw, ch) = (canvas_width as f32, canvas_height as f32);
    let (left, top) = (p.offset_x, p.offset_y);
    let right = left + subject.width * p.scale;
    let bottom = top + subject.bottom * p.scale;
    (subject.touches_top && top > SLACK)
        || bottom < ch - SLACK
        || (subject.touches_left && left > SLACK)
        || (subject.touches_right && right < cw - SLACK)
}

/// Where the photo's left edge goes on the canvas: the head centred, unless a side of the
/// photo that cuts through the person would show. Then the head moves aside, a little, to
/// push that edge off the canvas. A photo too narrow to hide both of its cut sides is
/// split between them, so neither shows much.
fn place_across(subject: &Subject, scale: f32, cw: f32) -> f32 {
    let centred = cw / 2.0 - subject.head_centre_x * scale;
    // The range of positions that keeps each cut side off the canvas.
    let most = if subject.touches_left {
        0.0
    } else {
        f32::INFINITY
    };
    let least = if subject.touches_right {
        cw - subject.width * scale
    } else {
        f32::NEG_INFINITY
    };
    let wanted = if least <= most {
        centred.clamp(least, most)
    } else {
        (least + most) / 2.0
    };
    let aside = MAX_ASIDE * cw;
    wanted.clamp(centred - aside, centred + aside)
}

/// Places the subject on a canvas so the head meets the preset's targets.
pub fn frame(
    subject: &Subject,
    targets: &FramingTargets,
    canvas_width: u32,
    canvas_height: u32,
    scale_by: ScaleBy,
) -> Framing {
    let (cw, ch) = (canvas_width as f32, canvas_height as f32);
    let head_target = targets.head_size * ch;
    let mut notes = Vec::new();

    if subject.touches_top {
        notes.push(Note::TopCropped);
    }
    if subject.neck.is_none() && subject.face.is_none() {
        notes.push(Note::NoNeck);
    }
    if subject.several_people {
        notes.push(Note::SeveralPeople);
    }

    // Head height comes from the face, which hair, collars and a cut top don't affect. Without
    // one it needs a neck and an uncropped top; otherwise fall back to width.
    let from_face = subject.head_height_from_face();
    let by_height = from_face.or_else(|| subject.head_height().filter(|_| !subject.touches_top));
    let by_face = scale_by == ScaleBy::HeadHeight && from_face.is_some();
    let (mut scale, scaled_by) = match (scale_by, by_height) {
        (ScaleBy::HeadHeight, Some(height)) => (head_target / height, ScaleBy::HeadHeight),
        _ => (
            head_target * HEAD_WIDTH_PER_HEIGHT / subject.head_width.max(1.0),
            ScaleBy::HeadWidth,
        ),
    };
    if scaled_by != scale_by {
        notes.push(Note::FellBack);
    }
    // A photo too short for the canvas at this size: enlarge so it fills the height, up to
    // a limit. A little short, and the body is moved down instead (below).
    let target = scale;
    let fills = if subject.touches_top {
        // Cut at both ends: only enlarging hides both edges.
        ch / subject.bottom.max(1.0)
    } else {
        let span = (subject.bottom - subject.top).max(1.0);
        let short = ch - (targets.top_margin * ch + span * target);
        if short > MAX_DROP * ch {
            (1.0 - targets.top_margin) * ch / span
        } else {
            target
        }
    };
    if fills > target {
        scale = fills.min(target * MAX_ENLARGE);
        notes.push(Note::Enlarged);
    }

    let offset_x = place_across(subject, scale, cw);
    if (offset_x - (cw / 2.0 - subject.head_centre_x * scale)).abs() > 0.5 {
        notes.push(Note::MovedAside);
    }
    let mut offset_y = match (subject.touches_top, subject.neck) {
        // The real top is unknown, so put the neck where it would normally be.
        (true, Some(neck)) => (targets.top_margin + targets.head_size) * ch - neck * scale,
        _ => targets.top_margin * ch - subject.top * scale,
    };
    if subject.touches_top {
        // Keep the cut edge of the photo above the canvas, or the head looks flat-topped.
        offset_y = offset_y.min(0.0);
    }
    // Don't leave the body ending in a hard line above the canvas bottom.
    let body_bottom = offset_y + subject.bottom * scale;
    if body_bottom < ch {
        offset_y += ch - body_bottom;
        // Not for a rounding error after enlarging to fill.
        if ch - body_bottom > 0.5 {
            notes.push(Note::MovedDown);
        }
    }

    let placement = Placement {
        scale,
        offset_x,
        offset_y,
    };
    if edge_shows(subject, placement, canvas_width, canvas_height) {
        notes.push(Note::EdgeShows);
    }

    Framing {
        placement,
        scaled_by,
        by_face,
        notes,
        anchor: (cw / 2.0, offset_y + subject.top * scale),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws a simple person: an elliptical head, a neck, and sloping shoulders down to
    /// the bottom edge. `head_top` may be negative to cut the head off.
    struct Figure {
        centre_x: f32,
        head_top: f32,
        head_width: f32,
        head_height: f32,
        neck_width: f32,
        neck_length: f32,
        shoulder_width: f32,
    }

    impl Figure {
        fn standard(centre_x: f32) -> Self {
            Self {
                centre_x,
                head_top: 150.0,
                head_width: 200.0,
                head_height: 260.0,
                neck_width: 110.0,
                neck_length: 60.0,
                shoulder_width: 560.0,
            }
        }

        fn contains(&self, x: f32, y: f32) -> bool {
            let (rx, ry) = (self.head_width / 2.0, self.head_height / 2.0);
            let cy = self.head_top + ry;
            let dx = (x - self.centre_x) / rx;
            let dy = (y - cy) / ry;
            let in_head = dx * dx + dy * dy <= 1.0;

            let neck_start = cy;
            let shoulders_start = self.head_top + self.head_height + self.neck_length;
            let in_neck = y >= neck_start && (x - self.centre_x).abs() <= self.neck_width / 2.0;
            let in_shoulders = y >= shoulders_start && {
                let half = (self.neck_width / 2.0 + (y - shoulders_start) * 3.0)
                    .min(self.shoulder_width / 2.0);
                (x - self.centre_x).abs() <= half
            };
            in_head || in_neck || in_shoulders
        }
    }

    fn draw(width: u32, height: u32, figures: &[&Figure]) -> Mask {
        Mask::from_fn(width, height, |x, y| {
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            image::Luma([if figures.iter().any(|f| f.contains(x, y)) {
                255
            } else {
                0
            }])
        })
    }

    const CANVAS: u32 = 1000;

    fn targets() -> FramingTargets {
        FramingTargets::default()
    }

    fn close(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn plain_head_lands_on_the_targets() {
        let mask = draw(800, 1000, &[&Figure::standard(400.0)]);
        let subject = analyse(&mask).unwrap();
        assert!(subject.neck.is_some());
        assert!(!subject.touches_top);
        assert!(
            close(subject.bottom, 1000.0, 3.0),
            "body runs to the photo's edge"
        );

        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        let top_on_canvas = subject.top * p.scale + p.offset_y;
        let centre_on_canvas = subject.head_centre_x * p.scale + p.offset_x;
        let head_on_canvas = subject.head_height().unwrap() * p.scale;

        assert!(close(
            top_on_canvas,
            targets().top_margin * CANVAS as f32,
            3.0
        ));
        assert!(close(centre_on_canvas, CANVAS as f32 / 2.0, 3.0));
        assert!(close(
            head_on_canvas,
            targets().head_size * CANVAS as f32,
            3.0
        ));
        assert_eq!(framing.scaled_by, ScaleBy::HeadHeight);
        assert!(
            framing.notes.is_empty(),
            "unexpected notes: {:?}",
            framing.notes
        );
    }

    #[test]
    fn big_hair_shrinks_the_head_when_scaling_by_width_but_not_by_height() {
        let plain = Figure::standard(400.0);
        let big_hair = Figure {
            head_width: 320.0,
            ..Figure::standard(400.0)
        };
        let plain = analyse(&draw(800, 1000, &[&plain])).unwrap();
        let big_hair = analyse(&draw(800, 1000, &[&big_hair])).unwrap();
        let scale = |subject: &Subject, by| {
            frame(subject, &targets(), CANVAS, CANVAS, by)
                .placement
                .scale
        };

        let by_height = scale(&big_hair, ScaleBy::HeadHeight) / scale(&plain, ScaleBy::HeadHeight);
        let by_width = scale(&big_hair, ScaleBy::HeadWidth) / scale(&plain, ScaleBy::HeadWidth);
        // Wider hair moves the narrowest neck row down slightly, so allow a little drift.
        assert!(close(by_height, 1.0, 0.1), "height ratio {by_height}");
        assert!(by_width < 0.8, "width ratio {by_width}");
    }

    #[test]
    fn cropped_head_is_flagged_and_its_cut_edge_stays_off_canvas() {
        let figure = Figure {
            head_top: -60.0,
            ..Figure::standard(400.0)
        };
        let subject = analyse(&draw(800, 1000, &[&figure])).unwrap();
        assert!(subject.touches_top);

        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        assert!(framing.notes.contains(&Note::TopCropped));
        assert_ne!(framing.scaled_by, ScaleBy::HeadHeight);
        assert!(
            p.offset_y <= 0.0,
            "photo top edge is visible at {}",
            p.offset_y
        );
        assert!(close(
            subject.head_centre_x * p.scale + p.offset_x,
            CANVAS as f32 / 2.0,
            3.0
        ));
    }

    #[test]
    fn centres_on_the_larger_of_two_separate_people() {
        let big = Figure::standard(250.0);
        let small = Figure {
            head_top: 500.0,
            head_width: 90.0,
            head_height: 120.0,
            neck_width: 50.0,
            neck_length: 30.0,
            shoulder_width: 200.0,
            centre_x: 900.0,
        };
        let subject = analyse(&draw(1100, 1000, &[&big, &small])).unwrap();
        assert!(close(subject.head_centre_x, 250.0, 4.0));
        assert!(!subject.several_people);
    }

    #[test]
    fn two_people_touching_are_flagged() {
        let left = Figure::standard(300.0);
        let right = Figure::standard(600.0);
        let subject = analyse(&draw(900, 1000, &[&left, &right])).unwrap();
        assert!(subject.several_people);
    }

    #[test]
    fn a_stray_blob_above_the_head_is_ignored() {
        let figure = Figure::standard(400.0);
        let mut mask = draw(800, 1000, &[&figure]);
        for y in 10..30 {
            for x in 50..70 {
                mask.put_pixel(x, y, image::Luma([255]));
            }
        }
        let subject = analyse(&mask).unwrap();
        assert!(
            subject.top > 100.0,
            "top {} came from the blob",
            subject.top
        );
    }

    #[test]
    fn head_without_shoulders_falls_back_to_width() {
        // Only a head, filling the frame down to the bottom edge: no neck to find.
        let mask = Mask::from_fn(600, 600, |x, y| {
            let (dx, dy) = ((x as f32 - 300.0) / 200.0, (y as f32 - 400.0) / 300.0);
            image::Luma([if dx * dx + dy * dy <= 1.0 { 255 } else { 0 }])
        });
        let subject = analyse(&mask).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        assert!(framing.notes.contains(&Note::NoNeck));
        assert_eq!(framing.scaled_by, ScaleBy::HeadWidth);
    }

    #[test]
    fn a_tight_crop_is_enlarged_rather_than_left_floating() {
        // A tight crop: the head is large in the photo, so at the target size the
        // photo's bottom edge would sit above the canvas bottom.
        let figure = Figure {
            head_top: 40.0,
            head_width: 320.0,
            head_height: 420.0,
            neck_width: 170.0,
            neck_length: 60.0,
            shoulder_width: 760.0,
            centre_x: 400.0,
        };
        let subject = analyse(&draw(800, 700, &[&figure])).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        assert!(framing.notes.contains(&Note::Enlarged));
        assert!(
            !framing.notes.contains(&Note::MovedDown),
            "{:?}",
            framing.notes
        );
        assert!(p.offset_y + subject.bottom * p.scale >= CANVAS as f32 - 0.5);
    }

    /// The standard figure's scale at the preset's head size, from a photo tall enough
    /// that nothing else changes it.
    fn standard_scale() -> f32 {
        let subject = analyse(&draw(800, 1000, &[&Figure::standard(400.0)])).unwrap();
        frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight)
            .placement
            .scale
    }

    /// The standard figure in a photo cut off so that, at the preset's head size, its body
    /// ends `short` pixels above the canvas bottom.
    fn short_by(short: f32) -> (Subject, Framing) {
        let scale = standard_scale();
        let canvas = CANVAS as f32;
        let span = (canvas * (1.0 - targets().top_margin) - short) / scale;
        let height = (150.0 + span).round() as u32;
        let subject = analyse(&draw(800, height, &[&Figure::standard(400.0)])).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        (subject, framing)
    }

    fn top_and_bottom(subject: &Subject, p: Placement) -> (f32, f32) {
        (
            subject.top * p.scale + p.offset_y,
            subject.bottom * p.scale + p.offset_y,
        )
    }

    #[test]
    fn a_body_a_little_short_is_moved_down_keeping_the_head_size() {
        let (subject, framing) = short_by(50.0);
        let p = framing.placement;
        assert!(framing.notes.contains(&Note::MovedDown));
        assert!(!framing.notes.contains(&Note::Enlarged));
        assert!(close(p.scale, standard_scale(), 0.02 * p.scale));
        let (_, bottom) = top_and_bottom(&subject, p);
        assert!(bottom >= CANVAS as f32 - 0.5);
    }

    #[test]
    fn a_body_well_short_is_enlarged_to_fill_keeping_the_top_margin() {
        let (subject, framing) = short_by(300.0);
        let p = framing.placement;
        assert!(framing.notes.contains(&Note::Enlarged));
        assert!(
            !framing.notes.contains(&Note::MovedDown),
            "{:?}",
            framing.notes
        );
        assert!(p.scale > standard_scale() * 1.2);
        let (top, bottom) = top_and_bottom(&subject, p);
        assert!(
            close(top, targets().top_margin * CANVAS as f32, 2.0),
            "top {top}"
        );
        assert!(bottom >= CANVAS as f32 - 0.5);
        assert!(!framing.notes.contains(&Note::EdgeShows));
    }

    #[test]
    fn a_very_short_body_is_enlarged_only_so_far_then_moved_down() {
        // Cut off above the neck, so sized by the head's width, here and in a full photo.
        let by_width = |height| {
            let subject = analyse(&draw(800, height, &[&Figure::standard(400.0)])).unwrap();
            let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadWidth);
            (subject, framing)
        };
        let full = by_width(1000).1.placement.scale;
        let (subject, framing) = by_width(380);
        let p = framing.placement;
        assert!(framing.notes.contains(&Note::Enlarged));
        assert!(framing.notes.contains(&Note::MovedDown));
        assert!(
            close(p.scale, full * MAX_ENLARGE, 0.03 * p.scale),
            "{}",
            p.scale / full
        );
        let (top, bottom) = top_and_bottom(&subject, p);
        assert!(top > targets().top_margin * CANVAS as f32 + 10.0);
        assert!(bottom >= CANVAS as f32 - 0.5);
    }

    #[test]
    fn a_cut_side_is_pushed_off_the_canvas_by_moving_the_head_aside() {
        // Broad shoulders cut by the photo's right edge, which would show with the head
        // centred: it's about 350px from the head's centre.
        let figure = Figure {
            shoulder_width: 800.0,
            ..Figure::standard(450.0)
        };
        let subject = analyse(&draw(796, 1000, &[&figure])).unwrap();
        assert!(subject.touches_right && !subject.touches_left);
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        let right = p.offset_x + subject.width * p.scale;
        let head = subject.head_centre_x * p.scale + p.offset_x;
        let canvas = CANVAS as f32;
        assert!(right >= canvas - 0.5, "the cut edge shows at {right}");
        // The photo moves right to push its right edge out, taking the head with it.
        assert!(head > canvas / 2.0 + 5.0, "the head moved right: {head}");
        assert!(head <= canvas / 2.0 + MAX_ASIDE * canvas + 0.5);
        assert!(framing.notes.contains(&Note::MovedAside));
        assert!(!framing.notes.contains(&Note::EdgeShows));
    }

    #[test]
    fn a_photo_too_narrow_for_its_cut_sides_shows_a_little_of_each() {
        // Shoulders cut on both sides of a narrow photo.
        let figure = Figure {
            shoulder_width: 800.0,
            ..Figure::standard(300.0)
        };
        let subject = analyse(&draw(600, 1000, &[&figure])).unwrap();
        assert!(subject.touches_left && subject.touches_right);
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        let (left, right) = (
            p.offset_x,
            CANVAS as f32 - (p.offset_x + subject.width * p.scale),
        );
        assert!(left > 0.0 && right > 0.0, "too narrow to hide either");
        assert!(close(left, right, 2.0), "split evenly: {left} and {right}");
        assert!(framing.notes.contains(&Note::EdgeShows));
    }

    #[test]
    fn short_photo_cut_at_both_ends_is_enlarged_to_hide_both_edges() {
        // Cut through the face at the top and through the chest at the bottom.
        let figure = Figure {
            head_top: -200.0,
            ..Figure::standard(400.0)
        };
        let subject = analyse(&draw(800, 400, &[&figure])).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        assert!(framing.notes.contains(&Note::Enlarged));
        assert!(p.offset_y <= 0.0);
        assert!(p.offset_y + subject.bottom * p.scale >= CANVAS as f32 - 0.5);
    }

    #[test]
    fn neck_is_found_when_the_shoulders_widen_low_in_a_tight_crop() {
        // Photo ends just below the shoulders' slope.
        let mask = draw(800, 560, &[&Figure::standard(400.0)]);
        assert!(analyse(&mask).unwrap().neck.is_some());
    }

    #[test]
    fn shrinking_by_hand_reveals_the_photo_edge_and_is_noted() {
        let subject = analyse(&draw(800, 1000, &[&Figure::standard(400.0)])).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let auto = framing.placement;
        assert!(
            !framing
                .notes_for(&subject, auto, CANVAS, CANVAS)
                .contains(&Note::EdgeShows)
        );

        let shrunk = framing.nudged(
            Nudge {
                zoom: 0.4,
                ..Nudge::default()
            },
            CANVAS,
            CANVAS,
        );
        assert!(
            framing
                .notes_for(&subject, shrunk, CANVAS, CANVAS)
                .contains(&Note::EdgeShows)
        );
    }

    #[test]
    fn body_cut_by_a_table_counts_as_a_cut_edge() {
        // The mask stops 100px above the photo's bottom, as when a desk hides the body.
        let mut mask = draw(800, 1000, &[&Figure::standard(400.0)]);
        for y in 900..1000 {
            for x in 0..800 {
                mask.put_pixel(x, y, image::Luma([0]));
            }
        }
        let subject = analyse(&mask).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let shrunk = framing.nudged(
            Nudge {
                zoom: 0.6,
                ..Nudge::default()
            },
            CANVAS,
            CANVAS,
        );
        assert!(
            framing
                .notes_for(&subject, shrunk, CANVAS, CANVAS)
                .contains(&Note::EdgeShows)
        );
    }

    #[test]
    fn zoom_keeps_the_top_of_the_head_still() {
        let subject = analyse(&draw(800, 1000, &[&Figure::standard(400.0)])).unwrap();
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let zoomed = framing.nudged(
            Nudge {
                zoom: 1.25,
                ..Nudge::default()
            },
            CANVAS,
            CANVAS,
        );
        let top = |p: Placement| {
            (
                subject.head_centre_x * p.scale + p.offset_x,
                subject.top * p.scale + p.offset_y,
            )
        };
        let (before, after) = (top(framing.placement), top(zoomed));
        assert!(zoomed.scale > framing.placement.scale);
        assert!(close(before.0, after.0, 0.5) && close(before.1, after.1, 0.5));

        let shifted = framing.nudged(
            Nudge {
                x: 0.1,
                ..Nudge::default()
            },
            CANVAS,
            CANVAS,
        );
        assert!(close(
            shifted.offset_x - framing.placement.offset_x,
            100.0,
            0.01
        ));
    }

    /// A level face centred at (x, y), `size` from the eyes to the mouth and between the
    /// eyes, in photo pixels.
    fn face_at(x: f32, y: f32, size: f32) -> Face {
        let half = size / 2.0;
        Face {
            score: 0.9,
            bounds: [x - size, y - 1.5 * size, 2.0 * size, 2.6 * size],
            points: [
                [x - half, y - half],
                [x + half, y - half],
                [x, y],
                [x - size / 3.0, y + half],
                [x + size / 3.0, y + half],
            ],
        }
    }

    #[test]
    fn a_face_in_the_head_sets_the_head_size() {
        let subject = analyse(&draw(800, 1000, &[&Figure::standard(400.0)])).unwrap();
        let by_neck = subject.head_height().unwrap();
        // A face that makes the head 20% taller than the neck does.
        let size = 1.2 * by_neck / HEAD_PER_EYE_TO_MOUTH;
        let subject = subject.with_face(&[face_at(400.0, 330.0, size)], 800);
        assert!(subject.face.is_some());

        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        assert!(framing.by_face);
        assert_eq!(framing.scaled_by, ScaleBy::HeadHeight);
        let from_face = 1.2 * by_neck * framing.placement.scale;
        assert!(
            close(from_face, targets().head_size * CANVAS as f32, 2.0),
            "the face's head height is {from_face} on the canvas"
        );
    }

    #[test]
    fn faces_outside_the_head_or_cut_off_are_ignored() {
        let subject = analyse(&draw(800, 1000, &[&Figure::standard(400.0)])).unwrap();
        let elsewhere = [
            face_at(700.0, 330.0, 50.0), // beside the head
            face_at(400.0, 800.0, 50.0), // down on the body
            face_at(400.0, 980.0, 50.0), // cut off by the bottom edge
        ];
        assert_eq!(subject.clone().with_face(&elsewhere, 800).face, None);

        let mut squashed = face_at(400.0, 330.0, 50.0);
        // The mouth almost level with the eyes: not a believable face.
        for point in &mut squashed.points[3..] {
            point[1] -= 40.0;
        }
        assert_eq!(subject.clone().with_face(&[squashed], 800).face, None);

        // The best believable face in the head is used, after the others.
        let mut faces = elsewhere.to_vec();
        faces.push(face_at(400.0, 330.0, 50.0));
        let face = subject.with_face(&faces, 800).face.unwrap();
        assert!(close(face.centre_y, 330.0, 0.01) && close(face.eye_to_mouth, 50.0, 0.01));
    }

    #[test]
    fn a_face_found_in_a_larger_photo_is_measured_in_the_masks_pixels() {
        let subject = analyse(&draw(800, 1000, &[&Figure::standard(400.0)])).unwrap();
        let face = subject
            .with_face(&[face_at(800.0, 660.0, 100.0)], 1600)
            .face
            .unwrap();
        assert!(close(face.centre_y, 330.0, 0.01) && close(face.eye_to_mouth, 50.0, 0.01));
    }

    #[test]
    fn a_face_sizes_a_head_with_its_top_cut_off() {
        let figure = Figure {
            head_top: -60.0,
            ..Figure::standard(400.0)
        };
        let subject = analyse(&draw(800, 1000, &[&figure])).unwrap();
        assert!(subject.touches_top);
        let subject = subject.with_face(&[face_at(400.0, 120.0, 70.0)], 800);

        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        let p = framing.placement;
        assert!(framing.by_face);
        assert!(framing.notes.contains(&Note::TopCropped));
        assert!(!framing.notes.contains(&Note::FellBack));
        assert!(
            p.offset_y <= 0.0,
            "photo top edge is visible at {}",
            p.offset_y
        );
        let head = 70.0 * HEAD_PER_EYE_TO_MOUTH * p.scale;
        assert!(
            head >= targets().head_size * CANVAS as f32 - 1.0,
            "the face's head height is {head} on the canvas"
        );
    }

    #[test]
    fn a_face_stands_in_for_a_missing_neck() {
        // Only a head, filling the frame down to the bottom edge: no neck to find.
        let figure = Figure {
            head_top: 100.0,
            head_height: 1200.0,
            ..Figure::standard(400.0)
        };
        let subject = analyse(&draw(800, 1000, &[&figure])).unwrap();
        assert!(subject.neck.is_none());
        let without = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        assert!(without.notes.contains(&Note::NoNeck));

        let subject = subject.with_face(&[face_at(400.0, 300.0, 60.0)], 800);
        let framing = frame(&subject, &targets(), CANVAS, CANVAS, ScaleBy::HeadHeight);
        assert!(framing.by_face);
        assert!(
            !framing.notes.contains(&Note::NoNeck) && !framing.notes.contains(&Note::FellBack),
            "notes: {:?}",
            framing.notes
        );
    }
}
