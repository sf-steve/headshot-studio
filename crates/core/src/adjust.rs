//! Per-photo adjustments made while drawing: how tight and soft the cut-out's edge is,
//! and the person's brightness and warmth. They're applied at output size inside
//! `compose`, measured against the canvas, so the preview and the export look the same.
//!
//! Brightness is only ever set by hand. Matching it from faces would make darker-skinned
//! people lighter and lighter-skinned people darker, because skin isn't a neutral
//! reference. Warmth can be evened out across a batch, measured on the near-neutral
//! parts of the person (white shirts, grey jackets), never on skin.

use image::{GrayImage, RgbImage};
use serde::{Deserialize, Serialize};

use crate::{Mask, Photo};

/// Adjustments for one photo. All zero (the default) leaves it as the model cut it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Adjust {
    /// 0 to 1: clears the half-see-through outer ring of the cut-out, where the old
    /// background shows through as a fringe. Never makes anything more solid.
    pub tighten: f32,
    /// 0 to 1: blurs the cut-out's edge for a gentler join.
    pub soften: f32,
    /// In stops, -1 to 1: the person's exposure, in linear light. Never the background.
    pub brightness: f32,
    /// -1 to 1: above zero the person is warmer (more red, less blue), below cooler.
    pub warmth: f32,
}

/// At full tighten, mask values below this fraction become clear.
const MAX_TIGHTEN: f32 = 0.5;
/// At full soften, the blur's spread as a fraction of the canvas's long edge (4 pixels on
/// a 1000-pixel picture).
const MAX_SOFTEN: f32 = 0.004;
/// At full warmth, red is raised and blue lowered by this many stops each.
const MAX_WARMTH: f32 = 0.25;
/// Evening out never moves a photo's warmth further than this.
pub const EVEN_OUT_LIMIT: f32 = 0.5;

/// A measured warmth: log2 of red over blue, in linear light, on the near-neutral parts
/// of the person. Zero is neutral; above zero is warm.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cast(pub f32);

impl Adjust {
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }

    /// Shapes the edge of `alpha`, the mask at output size, on a canvas whose long edge is
    /// `canvas_edge` pixels.
    pub(crate) fn shape_edge(&self, alpha: &mut GrayImage, canvas_edge: u32) {
        let tighten = self.tighten.clamp(0.0, 1.0) * MAX_TIGHTEN;
        if tighten > 0.0 {
            // Levels: `tighten` becomes clear, solid stays solid, and the ramp between is
            // stretched over what's left. Each value only ever goes down.
            let low = tighten * 255.0;
            for pixel in alpha.pixels_mut() {
                let value = (f32::from(pixel[0]) - low) / (255.0 - low) * 255.0;
                pixel[0] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
        let sigma = self.soften.clamp(0.0, 1.0) * MAX_SOFTEN * canvas_edge as f32;
        if sigma >= 0.3 {
            *alpha = image::imageops::blur(alpha, sigma);
        }
    }

    /// Whether brightness or warmth change anything.
    pub fn changes_colour(&self) -> bool {
        self.brightness != 0.0 || self.warmth != 0.0
    }

    /// Applies brightness and warmth to the person's colours, in linear light.
    pub(crate) fn tone(&self, colour: &mut RgbImage) {
        if !self.changes_colour() {
            return;
        }
        let exposure = self.brightness.clamp(-1.0, 1.0);
        let warmth = self.warmth.clamp(-1.0, 1.0) * MAX_WARMTH;
        // One table per channel: each is a gain in linear light.
        let tables = [exposure + warmth, exposure, exposure - warmth].map(|stops| {
            let gain = stops.exp2();
            let mut table = [0u8; 256];
            for (value, out) in table.iter_mut().enumerate() {
                *out = to_srgb(to_linear(value as u8) * gain);
            }
            table
        });
        for pixel in colour.pixels_mut() {
            for (channel, table) in pixel.0.iter_mut().zip(&tables) {
                *channel = table[usize::from(*channel)];
            }
        }
    }
}

/// Mask values at least this solid count as the person when measuring.
const MEASURE_SOLID: u8 = 230;
/// Most saturation (spread over the brightest channel, as stored) for a near-neutral
/// pixel. Skin and coloured clothing are well above it.
const NEUTRAL_SATURATION: f32 = 0.15;
/// Near-neutral pixels must be at least this share of the person to be measured.
const MIN_NEUTRAL_SHARE: f32 = 0.02;
const MIN_NEUTRAL_PIXELS: usize = 200;

/// Measures how warm `photo` looks on the near-neutral parts of the person, or `None` if
/// there aren't enough of them to tell (someone in colours, with no white or grey).
pub fn measure_cast(photo: &Photo, mask: &Mask) -> Option<Cast> {
    // A strong cast tints a white shirt enough to look coloured, which would leave it
    // out and underestimate the cast. So measure again, judging what's neutral with the
    // first reading taken off.
    let mut cast = Cast(0.0);
    for _ in 0..MEASURE_PASSES {
        cast = measure_once(photo, mask, cast)?;
    }
    Some(cast)
}

/// Two passes caught about 85% of a strong made-up cast (one caught 60%); more began
/// to count blue or orange clothing as neutral and drift towards its colour.
const MEASURE_PASSES: usize = 2;

/// One pass of `measure_cast`: what counts as neutral is judged with `assumed` taken off.
fn measure_once(photo: &Photo, mask: &Mask, assumed: Cast) -> Option<Cast> {
    // Stored red and blue values with the assumed cast taken off.
    let unshift = |stops: f32| {
        let gain = stops.exp2();
        let mut table = [0u8; 256];
        for (value, out) in table.iter_mut().enumerate() {
            *out = to_srgb(to_linear(value as u8) * gain);
        }
        table
    };
    let (red_table, blue_table) = (unshift(-assumed.0 / 2.0), unshift(assumed.0 / 2.0));
    let (mut red, mut blue) = (0.0f64, 0.0f64);
    let (mut neutral, mut person) = (0usize, 0usize);
    for (pixel, alpha) in photo.pixels().zip(mask.pixels()) {
        if alpha[0] < MEASURE_SOLID {
            continue;
        }
        person += 1;
        let [r, g, b] = pixel.0;
        let (r_off, b_off) = (red_table[usize::from(r)], blue_table[usize::from(b)]);
        let (high, low) = (r_off.max(g).max(b_off), r_off.min(g).min(b_off));
        // Not too dark to judge, and not blown out (a clipped channel hides the cast).
        if !(40..=250).contains(&high) || r.max(b) == 255 {
            continue;
        }
        if f32::from(high - low) / f32::from(high) > NEUTRAL_SATURATION {
            continue;
        }
        neutral += 1;
        red += f64::from(to_linear(r));
        blue += f64::from(to_linear(b));
    }
    let enough = (person as f32 * MIN_NEUTRAL_SHARE).max(MIN_NEUTRAL_PIXELS as f32);
    if (neutral as f32) < enough || blue <= 0.0 {
        return None;
    }
    Some(Cast((red / blue).log2() as f32))
}

/// The warmth setting for each photo that brings it towards the middle of the batch,
/// within `EVEN_OUT_LIMIT`. `None` for photos that couldn't be measured, which are left
/// alone. Measure the photos as they came, without any warmth already set.
pub fn even_out_warmth(casts: &[Option<Cast>]) -> Vec<Option<f32>> {
    let mut measured: Vec<f32> = casts.iter().flatten().map(|cast| cast.0).collect();
    if measured.is_empty() {
        return vec![None; casts.len()];
    }
    measured.sort_by(f32::total_cmp);
    let middle = measured.len() / 2;
    let target = if measured.len().is_multiple_of(2) {
        (measured[middle - 1] + measured[middle]) / 2.0
    } else {
        measured[middle]
    };
    casts
        .iter()
        .map(|cast| {
            // Warmth w moves log2(red / blue) by 2 * MAX_WARMTH * w.
            cast.map(|cast| {
                ((target - cast.0) / (2.0 * MAX_WARMTH)).clamp(-EVEN_OUT_LIMIT, EVEN_OUT_LIMIT)
            })
        })
        .collect()
}

fn to_linear(value: u8) -> f32 {
    let v = f32::from(value) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(linear: f32) -> u8 {
    let v = linear.clamp(0.0, 1.0);
    let encoded = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, Rgb};

    /// A soft edge: solid on the left, a ramp over 20 pixels, clear on the right.
    fn ramp() -> GrayImage {
        GrayImage::from_fn(60, 10, |x, _| {
            Luma([(255.0 * (1.0 - (x as f32 - 20.0) / 20.0)).clamp(0.0, 255.0) as u8])
        })
    }

    fn row(alpha: &GrayImage) -> Vec<u8> {
        (0..alpha.width())
            .map(|x| alpha.get_pixel(x, 5)[0])
            .collect()
    }

    #[test]
    fn nothing_set_changes_nothing() {
        let mut alpha = ramp();
        Adjust::default().shape_edge(&mut alpha, 1000);
        assert_eq!(alpha, ramp());
    }

    #[test]
    fn tightening_clears_the_soft_ring_and_keeps_the_solid_part() {
        let mut alpha = ramp();
        let adjust = Adjust {
            tighten: 1.0,
            ..Adjust::default()
        };
        adjust.shape_edge(&mut alpha, 1000);
        let (before, after) = (row(&ramp()), row(&alpha));
        assert!(after[..=20].iter().all(|&v| v == 255), "solid stays solid");
        assert!(
            before.iter().zip(&after).all(|(b, a)| a <= b),
            "never more solid: {after:?}"
        );
        let soft = |values: &[u8]| values.iter().filter(|&&v| v > 0 && v < 255).count();
        assert!(soft(&after) < soft(&before) * 2 / 3, "{after:?}");
        assert_eq!(after[35], 0, "the faint outer part is cleared");
    }

    #[test]
    fn softening_widens_the_edge_more_on_a_bigger_canvas() {
        // A hard edge.
        let hard = GrayImage::from_fn(60, 10, |x, _| Luma([if x < 30 { 255 } else { 0 }]));
        let soft_pixels = |canvas_edge: u32| {
            let mut alpha = hard.clone();
            let adjust = Adjust {
                soften: 1.0,
                ..Adjust::default()
            };
            adjust.shape_edge(&mut alpha, canvas_edge);
            row(&alpha).iter().filter(|&&v| v > 5 && v < 250).count()
        };
        assert!(soft_pixels(1000) > 2, "the edge is softened");
        assert!(
            soft_pixels(2000) > soft_pixels(1000),
            "scaled with the canvas"
        );
    }

    fn mean(image: &RgbImage) -> [f32; 3] {
        let n = (image.width() * image.height()) as f32;
        let mut sum = [0.0; 3];
        for pixel in image.pixels() {
            for (total, value) in sum.iter_mut().zip(pixel.0) {
                *total += f32::from(value);
            }
        }
        sum.map(|total| total / n)
    }

    /// A spread of colours, including skin tones, greys and near-white.
    fn swatch() -> RgbImage {
        let colours = [
            [224, 172, 140],
            [141, 85, 36],
            [60, 40, 30],
            [128, 128, 128],
            [230, 230, 225],
            [40, 60, 120],
        ];
        RgbImage::from_fn(60, 10, |x, _| Rgb(colours[(x / 10) as usize]))
    }

    #[test]
    fn no_colour_change_leaves_the_colours_alone() {
        let mut colour = swatch();
        let adjust = Adjust {
            tighten: 1.0,
            soften: 1.0,
            ..Adjust::default()
        };
        adjust.tone(&mut colour);
        assert_eq!(colour, swatch());
    }

    #[test]
    fn brightness_lightens_and_darkens_every_channel() {
        let tone = |brightness| {
            let mut colour = swatch();
            Adjust {
                brightness,
                ..Adjust::default()
            }
            .tone(&mut colour);
            mean(&colour)
        };
        let (dark, plain, light) = (tone(-0.5), mean(&swatch()), tone(0.5));
        for channel in 0..3 {
            assert!(dark[channel] < plain[channel] && plain[channel] < light[channel]);
        }
        // In linear light, half a stop is a fixed ratio for every colour: the darker
        // swatches change less in stored values than the light ones, but none is left out.
        let mut colour = swatch();
        Adjust {
            brightness: 0.5,
            ..Adjust::default()
        }
        .tone(&mut colour);
        for x in (0..60).step_by(10) {
            let (before, after) = (swatch().get_pixel(x, 0).0, colour.get_pixel(x, 0).0);
            assert!(after[1] > before[1], "{before:?} -> {after:?}");
        }
    }

    #[test]
    fn warmth_moves_red_against_blue() {
        let tone = |warmth| {
            let mut colour = swatch();
            Adjust {
                warmth,
                ..Adjust::default()
            }
            .tone(&mut colour);
            mean(&colour)
        };
        let (plain, warm, cool) = (mean(&swatch()), tone(0.6), tone(-0.6));
        assert!(warm[0] > plain[0] && warm[2] < plain[2], "{warm:?}");
        assert!(cool[0] < plain[0] && cool[2] > plain[2], "{cool:?}");
        assert_eq!(warm[1], plain[1], "green is left alone");
    }

    /// A person: a skin-coloured head over a grey shirt, the shirt tinted by `cast`.
    fn person(shirt: [u8; 3]) -> (Photo, Mask) {
        let photo = Photo::from_fn(100, 100, |_, y| {
            Rgb(if y < 50 { [224, 172, 140] } else { shirt })
        });
        let mask = Mask::from_fn(100, 100, |x, _| {
            Luma([if (20..80).contains(&x) { 255 } else { 0 }])
        });
        (photo, mask)
    }

    #[test]
    fn the_cast_is_measured_on_the_grey_shirt_not_the_skin() {
        let neutral = measure_cast(&person([150, 150, 150]).0, &person([150, 150, 150]).1)
            .expect("a grey shirt can be measured");
        assert!(
            neutral.0.abs() < 0.01,
            "a grey shirt reads as neutral: {neutral:?}"
        );
        let (photo, mask) = person([158, 150, 140]);
        let warm = measure_cast(&photo, &mask).unwrap();
        assert!(warm.0 > 0.1, "a warm shirt reads as warm: {warm:?}");
        let (photo, mask) = person([140, 150, 158]);
        let cool = measure_cast(&photo, &mask).unwrap();
        assert!(cool.0 < -0.1, "{cool:?}");

        // Someone in a red top has nothing neutral to go on.
        let (photo, mask) = person([200, 40, 50]);
        assert_eq!(measure_cast(&photo, &mask), None);
        // The background isn't measured: a grey backdrop with no person gives nothing.
        let blank = Mask::new(100, 100);
        assert_eq!(measure_cast(&person([150, 150, 150]).0, &blank), None);
    }

    #[test]
    fn evening_out_brings_photos_towards_the_middle_within_a_limit() {
        let casts = [
            Some(Cast(0.0)),
            Some(Cast(0.2)),
            None,
            Some(Cast(0.1)),
            Some(Cast(2.0)),
        ];
        let warmth = even_out_warmth(&casts);
        assert_eq!(warmth.len(), casts.len());
        let middle = 0.15; // the median of 0, 0.1, 0.2 and 2
        for (cast, setting) in casts.iter().zip(&warmth) {
            let (Some(cast), Some(setting)) = (cast, setting) else {
                assert!(
                    cast.is_none() && setting.is_none(),
                    "unmeasured photos are left alone"
                );
                continue;
            };
            assert!(setting.abs() <= EVEN_OUT_LIMIT);
            let after = cast.0 + 2.0 * MAX_WARMTH * setting;
            assert!(
                (after - middle).abs() <= (cast.0 - middle).abs() + 1e-6,
                "{cast:?} moved away from the middle"
            );
        }
        // The colder photo is warmed, the warmer ones cooled, and the far-off one is held
        // to the limit rather than dragged all the way.
        assert!(warmth[0].unwrap() > 0.0 && warmth[1].unwrap() < 0.0);
        assert_eq!(warmth[4], Some(-EVEN_OUT_LIMIT));
        assert_eq!(even_out_warmth(&[None, None]), vec![None, None]);
    }

    #[test]
    fn evening_out_then_measuring_again_matches() {
        // Applying the setting really does bring the measured casts together.
        let shirts = [[158, 150, 140], [150, 150, 150], [140, 150, 158]];
        let casts: Vec<_> = shirts
            .iter()
            .map(|&shirt| {
                let (photo, mask) = person(shirt);
                measure_cast(&photo, &mask)
            })
            .collect();
        let settings = even_out_warmth(&casts);
        let after: Vec<f32> = shirts
            .iter()
            .zip(&settings)
            .map(|(&shirt, setting)| {
                let (mut photo, mask) = person(shirt);
                Adjust {
                    warmth: setting.unwrap(),
                    ..Adjust::default()
                }
                .tone(&mut photo);
                measure_cast(&photo, &mask).unwrap().0
            })
            .collect();
        let spread = |values: &[f32]| {
            values.iter().cloned().fold(f32::MIN, f32::max)
                - values.iter().cloned().fold(f32::MAX, f32::min)
        };
        let before: Vec<f32> = casts.iter().map(|cast| cast.unwrap().0).collect();
        assert!(
            spread(&after) < spread(&before) / 3.0,
            "{before:?} -> {after:?}"
        );
    }
}
