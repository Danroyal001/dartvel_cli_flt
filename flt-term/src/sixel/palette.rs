//! Building a Sixel palette from a frame, and mapping pixels onto it fast.
//!
//! A frame with no more distinct colours than the palette allows (most UI
//! frames without heavy anti-aliasing) gets exactly its own colours. Any
//! other frame is quantized: a weighted median cut in OKLab over a 15-bit
//! histogram, refined by two k-means passes. Pixels are then mapped through
//! an exact-colour table (exact palettes) or a lazily filled 18-bit inverse
//! colour map, so a palette kept across frames costs one lookup per pixel.

use crate::color::{linear_table, Oklab};
use crate::frame::{Frame, PixelFormat, Rect};

/// Sixel colours are given in percent, so this is what a terminal shows for
/// a byte value.
#[inline]
pub(crate) fn byte_to_percent(byte: u8) -> u8 {
    ((byte as u32 * 100 + 127) / 255) as u8
}

#[inline]
pub(crate) fn percent_to_byte(percent: u8) -> u8 {
    ((percent as u32 * 255 + 50) / 100) as u8
}

/// Channel offsets of red, green and blue within a pixel.
#[inline]
pub(crate) fn channel_offsets(format: PixelFormat) -> (usize, usize, usize) {
    match format {
        PixelFormat::Rgba8 => (0, 1, 2),
        PixelFormat::Bgra8 => (2, 1, 0),
    }
}

#[inline]
pub(crate) fn pack(rgb: [u8; 3]) -> u32 {
    (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32
}

/// Open-addressing map from an exact colour to its palette index.
#[derive(Clone)]
struct ExactColors {
    /// `(packed colour + 1, index)`; 0 marks an empty slot.
    slots: Vec<(u32, u8)>,
    order: Vec<[u8; 3]>,
}

const EXACT_SLOTS: usize = 1024;

impl ExactColors {
    fn new() -> Self {
        ExactColors { slots: vec![(0, 0); EXACT_SLOTS], order: Vec::new() }
    }

    #[inline]
    fn slot_of(key: u32) -> usize {
        (key.wrapping_mul(2_654_435_761) >> 22) as usize
    }

    #[inline]
    fn get(&self, rgb: [u8; 3]) -> Option<u8> {
        let key = pack(rgb) + 1;
        let mut slot = Self::slot_of(key);
        loop {
            let (stored, index) = self.slots[slot];
            if stored == key {
                return Some(index);
            }
            if stored == 0 {
                return None;
            }
            slot = (slot + 1) & (EXACT_SLOTS - 1);
        }
    }

    /// Adds `rgb` if new. False once more than `limit` colours were seen.
    fn insert(&mut self, rgb: [u8; 3], limit: usize) -> bool {
        let key = pack(rgb) + 1;
        let mut slot = Self::slot_of(key);
        loop {
            let (stored, _) = self.slots[slot];
            if stored == key {
                return true;
            }
            if stored == 0 {
                if self.order.len() == limit {
                    return false;
                }
                self.slots[slot] = (key, self.order.len() as u8);
                self.order.push(rgb);
                return true;
            }
            slot = (slot + 1) & (EXACT_SLOTS - 1);
        }
    }
}

const UNKNOWN: u16 = u16::MAX;
const MAP_BITS: u32 = 6;

pub(crate) struct Palette {
    /// What the terminal shows for each entry (already rounded to percent).
    pub(crate) colors: Vec<[u8; 3]>,
    pub(crate) percents: Vec<[u8; 3]>,
    pub(crate) oklab: Vec<Oklab>,
    /// Entries sorted by lightness, for a pruned nearest search.
    by_lightness: Vec<(f32, u8)>,
    exact: Option<ExactColors>,
    inverse_map: Vec<u16>,
}

impl Palette {
    fn from_colors(source: &[[u8; 3]], exact: Option<ExactColors>) -> Palette {
        let percents: Vec<[u8; 3]> = source
            .iter()
            .map(|rgb| [byte_to_percent(rgb[0]), byte_to_percent(rgb[1]), byte_to_percent(rgb[2])])
            .collect();
        let colors: Vec<[u8; 3]> = percents
            .iter()
            .map(|p| [percent_to_byte(p[0]), percent_to_byte(p[1]), percent_to_byte(p[2])])
            .collect();
        let oklab: Vec<Oklab> = colors.iter().map(|rgb| Oklab::from_srgb(*rgb)).collect();
        let mut by_lightness: Vec<(f32, u8)> =
            oklab.iter().enumerate().map(|(index, color)| (color.lightness, index as u8)).collect();
        by_lightness.sort_by(|a, b| a.0.total_cmp(&b.0));
        Palette {
            colors,
            percents,
            oklab,
            by_lightness,
            exact,
            inverse_map: vec![UNKNOWN; 1 << (3 * MAP_BITS)],
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.colors.len()
    }

    /// The perceptually nearest entry, searching outward from the entries of
    /// similar lightness and stopping once lightness alone rules out the rest.
    pub(crate) fn nearest(&self, color: Oklab) -> u8 {
        let entries = &self.by_lightness;
        let start = entries.partition_point(|entry| entry.0 < color.lightness);
        let mut best_index = entries[start.min(entries.len() - 1)].1;
        let mut best_distance = f32::MAX;
        let (mut below, mut above) = (start, start);
        loop {
            let mut progressed = false;
            if above < entries.len() {
                let (lightness, index) = entries[above];
                let gap = lightness - color.lightness;
                if gap * gap < best_distance {
                    let distance = color.distance_squared(&self.oklab[index as usize]);
                    if distance < best_distance {
                        best_distance = distance;
                        best_index = index;
                    }
                    above += 1;
                    progressed = true;
                } else {
                    above = entries.len();
                }
            }
            if below > 0 {
                let (lightness, index) = entries[below - 1];
                let gap = color.lightness - lightness;
                if gap * gap < best_distance {
                    let distance = color.distance_squared(&self.oklab[index as usize]);
                    if distance < best_distance {
                        best_distance = distance;
                        best_index = index;
                    }
                    below -= 1;
                    progressed = true;
                } else {
                    below = 0;
                }
            }
            if !progressed {
                return best_index;
            }
        }
    }

    /// The palette entry a pixel is drawn with.
    #[inline]
    pub(crate) fn index_of(&mut self, rgb: [u8; 3]) -> u8 {
        if let Some(exact) = &self.exact {
            if let Some(index) = exact.get(rgb) {
                return index;
            }
        }
        let shift = 8 - MAP_BITS;
        let key = ((rgb[0] >> shift) as usize) << (2 * MAP_BITS)
            | ((rgb[1] >> shift) as usize) << MAP_BITS
            | (rgb[2] >> shift) as usize;
        let cached = self.inverse_map[key];
        if cached != UNKNOWN {
            return cached as u8;
        }
        let half = 1u8 << (shift - 1);
        let mask = !((1u8 << shift) - 1);
        let center = [(rgb[0] & mask) | half, (rgb[1] & mask) | half, (rgb[2] & mask) | half];
        let index = self.nearest(Oklab::from_srgb(center));
        self.inverse_map[key] = index as u16;
        index
    }

    /// Mean squared OKLab error of pixels sampled from `rects`, and the share
    /// of samples the palette represents badly.
    pub(crate) fn sample_error(&mut self, frame: &Frame, rects: &[Rect], poor_above: f32) -> (f32, f32) {
        let area: u64 = rects.iter().map(|rect| rect.width as u64 * rect.height as u64).sum();
        if area == 0 {
            return (0.0, 0.0);
        }
        // About 4096 samples, on a grid so thin features are still met.
        let step = ((area as f64 / 4096.0).sqrt().floor() as u32).max(1);
        let table = linear_table();
        let (mut total, mut poor, mut count) = (0f64, 0u32, 0u32);
        for rect in rects {
            let mut y = rect.y + (rect.height.min(step) / 2);
            while y < rect.y + rect.height {
                let mut x = rect.x + (rect.width.min(step) / 2);
                while x < rect.x + rect.width {
                    let rgb = frame.rgb(x, y);
                    let index = self.index_of(rgb);
                    let error = Oklab::from_srgb_with(table, rgb).distance_squared(&self.oklab[index as usize]);
                    total += error as f64;
                    if error > poor_above {
                        poor += 1;
                    }
                    count += 1;
                    x += step;
                }
                y += step;
            }
        }
        if count == 0 {
            return (0.0, 0.0);
        }
        ((total / count as f64) as f32, poor as f32 / count as f32)
    }
}

/// The frame's own colours, in order of first appearance, if there are no
/// more than `limit`.
fn exact_colors(frame: &Frame, limit: usize) -> Option<ExactColors> {
    let mut exact = ExactColors::new();
    let (red, green, blue) = channel_offsets(frame.format);
    for y in 0..frame.height as usize {
        let row = &frame.data[y * frame.stride..y * frame.stride + frame.width as usize * 4];
        let mut previous: Option<&[u8]> = None;
        for pixel in row.chunks_exact(4) {
            if previous.is_some_and(|before| before[..3] == pixel[..3]) {
                continue;
            }
            previous = Some(pixel);
            if !exact.insert([pixel[red], pixel[green], pixel[blue]], limit) {
                return None;
            }
        }
    }
    Some(exact)
}

struct WeightedColor {
    color: Oklab,
    weight: f32,
}

fn axis(color: &Oklab, which: usize) -> f32 {
    match which {
        0 => color.lightness,
        1 => color.green_red,
        _ => color.blue_yellow,
    }
}

fn weighted_mean(points: &[WeightedColor]) -> Oklab {
    let mut sum = [0f64; 3];
    let mut weight = 0f64;
    for point in points {
        let w = point.weight as f64;
        sum[0] += point.color.lightness as f64 * w;
        sum[1] += point.color.green_red as f64 * w;
        sum[2] += point.color.blue_yellow as f64 * w;
        weight += w;
    }
    let weight = weight.max(1e-9);
    Oklab {
        lightness: (sum[0] / weight) as f32,
        green_red: (sum[1] / weight) as f32,
        blue_yellow: (sum[2] / weight) as f32,
    }
}

/// Weighted squared spread of `points` along each axis.
fn spread(points: &[WeightedColor]) -> [f64; 3] {
    let mean = weighted_mean(points);
    let mut spread = [0f64; 3];
    for point in points {
        for (which, total) in spread.iter_mut().enumerate() {
            let offset = (axis(&point.color, which) - axis(&mean, which)) as f64;
            *total += offset * offset * point.weight as f64;
        }
    }
    spread
}

/// Median cut in OKLab, then k-means refinement. Returns sRGB colours.
fn quantize(frame: &Frame, max_colors: usize) -> Vec<[u8; 3]> {
    // A 15-bit histogram keeping each bin's mean, so near colours stay
    // distinct in the result. Large frames are sampled every other pixel.
    let step = if (frame.width as u64 * frame.height as u64) > 1_000_000 { 2 } else { 1 };
    let mut bins = vec![[0u32; 4]; 1 << 15];
    let (red, green, blue) = channel_offsets(frame.format);
    for y in (0..frame.height as usize).step_by(step) {
        let row = &frame.data[y * frame.stride..y * frame.stride + frame.width as usize * 4];
        for pixel in row.chunks_exact(4).step_by(step) {
            let (r, g, b) = (pixel[red] as u32, pixel[green] as u32, pixel[blue] as u32);
            let bin = &mut bins[((r >> 3) << 10 | (g >> 3) << 5 | (b >> 3)) as usize];
            bin[0] += 1;
            bin[1] += r;
            bin[2] += g;
            bin[3] += b;
        }
    }
    let table = linear_table();
    let mut points: Vec<WeightedColor> = bins
        .iter()
        .filter(|bin| bin[0] > 0)
        .map(|bin| {
            let mean = |sum: u32| ((sum + bin[0] / 2) / bin[0]) as u8;
            WeightedColor {
                color: Oklab::from_srgb_with(table, [mean(bin[1]), mean(bin[2]), mean(bin[3])]),
                weight: bin[0] as f32,
            }
        })
        .collect();
    if points.len() <= max_colors {
        return points.iter().map(|point| point.color.to_srgb()).collect();
    }

    // Median cut: split the box with the largest weighted spread at the
    // weighted median of its widest axis.
    let mut boxes: Vec<(usize, usize, f64)> = vec![(0, points.len(), spread(&points).iter().sum())];
    while boxes.len() < max_colors {
        let Some((chosen, _)) = boxes
            .iter()
            .enumerate()
            .filter(|(_, (start, end, _))| end - start > 1)
            .max_by(|a, b| a.1 .2.total_cmp(&b.1 .2))
        else {
            break;
        };
        let (start, end, _) = boxes[chosen];
        let members = &mut points[start..end];
        let widths = spread(members);
        let widest = (0..3).max_by(|a, b| widths[*a].total_cmp(&widths[*b])).unwrap();
        members.sort_by(|a, b| axis(&a.color, widest).total_cmp(&axis(&b.color, widest)));
        let half: f32 = members.iter().map(|point| point.weight).sum::<f32>() / 2.0;
        let mut running = 0f32;
        let mut split = 1;
        for (offset, point) in members.iter().enumerate() {
            running += point.weight;
            if running >= half {
                split = (offset + 1).clamp(1, members.len() - 1);
                break;
            }
        }
        let middle = start + split;
        boxes[chosen] = (start, middle, spread(&points[start..middle]).iter().sum());
        boxes.push((middle, end, spread(&points[middle..end]).iter().sum()));
    }
    let mut centers: Vec<Oklab> = boxes.iter().map(|(start, end, _)| weighted_mean(&points[*start..*end])).collect();

    // Two k-means passes over the histogram points.
    for _ in 0..2 {
        let palette = Palette::from_oklab_centers(&centers);
        let mut sums = vec![[0f64; 4]; centers.len()];
        for point in &points {
            let index = palette.nearest(point.color) as usize;
            let w = point.weight as f64;
            sums[index][0] += point.color.lightness as f64 * w;
            sums[index][1] += point.color.green_red as f64 * w;
            sums[index][2] += point.color.blue_yellow as f64 * w;
            sums[index][3] += w;
        }
        for (center, sum) in centers.iter_mut().zip(&sums) {
            if sum[3] > 0.0 {
                *center = Oklab {
                    lightness: (sum[0] / sum[3]) as f32,
                    green_red: (sum[1] / sum[3]) as f32,
                    blue_yellow: (sum[2] / sum[3]) as f32,
                };
            }
        }
    }
    let mut colors: Vec<[u8; 3]> = centers.iter().map(|center| center.to_srgb()).collect();
    colors.sort_unstable_by_key(|rgb| pack(*rgb));
    colors.dedup();
    colors
}

impl Palette {
    /// A search-only palette over OKLab centres (used inside k-means).
    fn from_oklab_centers(centers: &[Oklab]) -> Palette {
        let mut by_lightness: Vec<(f32, u8)> =
            centers.iter().enumerate().map(|(index, color)| (color.lightness, index as u8)).collect();
        by_lightness.sort_by(|a, b| a.0.total_cmp(&b.0));
        Palette {
            colors: Vec::new(),
            percents: Vec::new(),
            oklab: centers.to_vec(),
            by_lightness,
            exact: None,
            inverse_map: Vec::new(),
        }
    }

    /// The palette for `frame`: its exact colours if they fit, else a
    /// quantized one.
    pub(crate) fn build(frame: &Frame, max_colors: usize) -> Palette {
        match exact_colors(frame, max_colors) {
            Some(exact) => {
                let colors = exact.order.clone();
                Palette::from_colors(&colors, Some(exact))
            }
            None => Palette::from_colors(&quantize(frame, max_colors), None),
        }
    }
}
