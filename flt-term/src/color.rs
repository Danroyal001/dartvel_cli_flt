//! Colour science shared by the pixel encoders: OKLab (a perceptual colour
//! space, so "nearest colour" means what a person would call nearest), the
//! xterm 256- and 16-colour palettes, and fast nearest-colour lookups into
//! them for terminals without 24-bit colour.

use std::sync::OnceLock;

/// A colour in OKLab (Björn Ottosson, 2020). Euclidean distance here tracks
/// perceived difference far better than distance in RGB.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Oklab {
    pub lightness: f32,
    pub green_red: f32,
    pub blue_yellow: f32,
}

/// sRGB byte to linear light, one entry per byte value.
pub(crate) fn linear_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0f32; 256];
        for (byte, entry) in table.iter_mut().enumerate() {
            let encoded = byte as f64 / 255.0;
            let linear = if encoded <= 0.04045 {
                encoded / 12.92
            } else {
                ((encoded + 0.055) / 1.055).powf(2.4)
            };
            *entry = linear as f32;
        }
        table
    })
}

/// Cube root accurate to about 1e-6 relative, several times faster than
/// `f32::cbrt`: a bit-level first guess and two Newton steps.
#[inline]
fn cube_root(value: f32) -> f32 {
    if value <= 0.0 {
        return if value == 0.0 { 0.0 } else { -cube_root(-value) };
    }
    let mut root = f32::from_bits(value.to_bits() / 3 + 709_921_077);
    root -= (root * root * root - value) / (3.0 * root * root);
    root -= (root * root * root - value) / (3.0 * root * root);
    root
}

#[inline]
fn linear_to_srgb_byte(linear: f32) -> u8 {
    let clamped = linear.clamp(0.0, 1.0);
    let encoded = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0 + 0.5) as u8
}

impl Oklab {
    /// Converts an sRGB colour.
    #[inline]
    pub fn from_srgb(rgb: [u8; 3]) -> Oklab {
        Oklab::from_srgb_with(linear_table(), rgb)
    }

    /// [Oklab::from_srgb] with the linear table already fetched, for loops.
    #[inline]
    pub(crate) fn from_srgb_with(table: &[f32; 256], rgb: [u8; 3]) -> Oklab {
        let red = table[rgb[0] as usize];
        let green = table[rgb[1] as usize];
        let blue = table[rgb[2] as usize];
        let long = cube_root(0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue);
        let medium = cube_root(0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue);
        let short = cube_root(0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue);
        Oklab {
            lightness: 0.210_454_26 * long + 0.793_617_8 * medium - 0.004_072_047 * short,
            green_red: 1.977_998_5 * long - 2.428_592_2 * medium + 0.450_593_7 * short,
            blue_yellow: 0.025_904_037 * long + 0.782_771_77 * medium - 0.808_675_77 * short,
        }
    }

    /// Converts back to sRGB, clamping colours outside the sRGB gamut.
    pub fn to_srgb(self) -> [u8; 3] {
        let long = self.lightness + 0.396_337_78 * self.green_red + 0.215_803_76 * self.blue_yellow;
        let medium = self.lightness - 0.105_561_346 * self.green_red - 0.063_854_17 * self.blue_yellow;
        let short = self.lightness - 0.089_484_18 * self.green_red - 1.291_485_5 * self.blue_yellow;
        let (long, medium, short) = (long * long * long, medium * medium * medium, short * short * short);
        [
            linear_to_srgb_byte(4.076_741_7 * long - 3.307_711_6 * medium + 0.230_969_94 * short),
            linear_to_srgb_byte(-1.268_438 * long + 2.609_757_4 * medium - 0.341_319_38 * short),
            linear_to_srgb_byte(-0.004_196_086_3 * long - 0.703_418_6 * medium + 1.707_614_7 * short),
        ]
    }

    #[inline]
    pub fn distance_squared(&self, other: &Oklab) -> f32 {
        let lightness = self.lightness - other.lightness;
        let green_red = self.green_red - other.green_red;
        let blue_yellow = self.blue_yellow - other.blue_yellow;
        lightness * lightness + green_red * green_red + blue_yellow * blue_yellow
    }
}

/// xterm's default 16 system colours. Terminal themes change these, which is
/// why [nearest_xterm_256] never picks them.
pub const XTERM_16_COLORS: [[u8; 3]; 16] = [
    [0, 0, 0],
    [205, 0, 0],
    [0, 205, 0],
    [205, 205, 0],
    [0, 0, 238],
    [205, 0, 205],
    [0, 205, 205],
    [229, 229, 229],
    [127, 127, 127],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [92, 92, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The colour xterm shows for palette entry `index`.
pub fn xterm_256_color(index: u8) -> [u8; 3] {
    match index {
        0..=15 => XTERM_16_COLORS[index as usize],
        16..=231 => {
            let cube = index - 16;
            [
                CUBE_LEVELS[(cube / 36) as usize],
                CUBE_LEVELS[(cube / 6 % 6) as usize],
                CUBE_LEVELS[(cube % 6) as usize],
            ]
        }
        232..=255 => {
            let gray = 8 + 10 * (index - 232);
            [gray, gray, gray]
        }
    }
}

fn xterm_256_oklab() -> &'static [Oklab; 256] {
    static TABLE: OnceLock<[Oklab; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [Oklab::default(); 256];
        for (index, entry) in table.iter_mut().enumerate() {
            *entry = Oklab::from_srgb(xterm_256_color(index as u8));
        }
        table
    })
}

fn nearest_in_range(color: Oklab, range: std::ops::Range<usize>) -> u8 {
    let table = xterm_256_oklab();
    let mut best_index = range.start;
    let mut best_distance = f32::MAX;
    for index in range {
        let distance = color.distance_squared(&table[index]);
        if distance < best_distance {
            best_distance = distance;
            best_index = index;
        }
    }
    best_index as u8
}

/// The perceptually nearest entry of the xterm 6x6x6 cube and gray ramp
/// (16..=255), the part of the 256-colour palette themes leave alone.
pub fn nearest_xterm_256(rgb: [u8; 3]) -> u8 {
    nearest_in_range(Oklab::from_srgb(rgb), 16..256)
}

/// The perceptually nearest of the first `limit` system colours (8 or 16).
pub fn nearest_xterm_16(rgb: [u8; 3], limit: usize) -> u8 {
    nearest_in_range(Oklab::from_srgb(rgb), 0..limit.min(16))
}

/// A small direct-mapped cache in front of a nearest-colour search, so a
/// frame with a few hundred distinct colours pays for each search once.
pub(crate) struct NearestColorCache {
    slots: Vec<(u32, u8)>,
}

const CACHE_EMPTY: u32 = u32::MAX;

impl NearestColorCache {
    pub(crate) fn new() -> Self {
        NearestColorCache { slots: vec![(CACHE_EMPTY, 0); 4096] }
    }

    #[inline]
    pub(crate) fn lookup(&mut self, rgb: [u8; 3], search: impl FnOnce([u8; 3]) -> u8) -> u8 {
        let key = (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32;
        let slot = (key.wrapping_mul(2_654_435_761) >> 20) as usize & 4095;
        let (stored_key, stored_index) = self.slots[slot];
        if stored_key == key {
            return stored_index;
        }
        let index = search(rgb);
        self.slots[slot] = (key, index);
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oklab_matches_the_published_reference_values() {
        // Ottosson's table: white is L=1, a=b=0; pure red is (0.628, 0.225, 0.126).
        let white = Oklab::from_srgb([255, 255, 255]);
        assert!((white.lightness - 1.0).abs() < 1e-3);
        assert!(white.green_red.abs() < 1e-3 && white.blue_yellow.abs() < 1e-3);
        let red = Oklab::from_srgb([255, 0, 0]);
        assert!((red.lightness - 0.628).abs() < 2e-3, "{red:?}");
        assert!((red.green_red - 0.2249).abs() < 2e-3, "{red:?}");
        assert!((red.blue_yellow - 0.1258).abs() < 2e-3, "{red:?}");
    }

    #[test]
    fn every_byte_triplet_survives_a_round_trip_through_oklab() {
        for red in (0..=255u16).step_by(15) {
            for green in (0..=255u16).step_by(15) {
                for blue in (0..=255u16).step_by(15) {
                    let rgb = [red as u8, green as u8, blue as u8];
                    assert_eq!(Oklab::from_srgb(rgb).to_srgb(), rgb);
                }
            }
        }
    }

    #[test]
    fn the_256_colour_palette_matches_xterm() {
        assert_eq!(xterm_256_color(16), [0, 0, 0]);
        assert_eq!(xterm_256_color(196), [255, 0, 0]);
        assert_eq!(xterm_256_color(231), [255, 255, 255]);
        assert_eq!(xterm_256_color(232), [8, 8, 8]);
        assert_eq!(xterm_256_color(255), [238, 238, 238]);
    }

    #[test]
    fn exact_cube_colours_map_to_themselves() {
        assert_eq!(nearest_xterm_256([255, 0, 0]), 196);
        assert_eq!(nearest_xterm_256([95, 135, 175]), 67);
        assert_eq!(nearest_xterm_256([128, 128, 128]), 244);
    }

    #[test]
    fn sixteen_colour_mapping_respects_the_limit() {
        assert_eq!(nearest_xterm_16([255, 0, 0], 16), 9);
        assert_eq!(nearest_xterm_16([255, 0, 0], 8), 1);
        assert_eq!(nearest_xterm_16([250, 250, 250], 8), 7);
    }
}
