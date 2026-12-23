//! Sixel output: frames drawn as DEC Sixel images, for terminals without
//! the Kitty graphics protocol (xterm, foot, WezTerm, mlterm, Windows
//! Terminal, contour, tmux 3.4+).

use crate::frame::{CellMetrics, Frame, FrameEncoder, Multiplexer, Rect};

mod palette;

use palette::{channel_offsets, Palette};

/// How colours between palette entries are approximated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dither {
    /// Each pixel takes its nearest palette colour. Best for UI: flat
    /// colours stay flat and unchanged regions encode identically.
    None,
    /// An 8x8 Bayer pattern. Stable from frame to frame (a pixel's offset
    /// depends only on its position), so animation does not shimmer.
    Ordered,
    /// Floyd-Steinberg error diffusion, kept inside each damaged region.
    /// Smoothest gradients, but noisy when content moves.
    FloydSteinberg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SixelOptions {
    /// Palette size, 2 to 256. Most terminals offer 256 colour registers.
    pub max_colors: u16,
    pub dither: Dither,
    /// Wraps each image for passthrough to the terminal outside a
    /// multiplexer. tmux needs `set -g allow-passthrough on` (3.3+); tmux
    /// 3.4+ built with Sixel support can take Sixel directly (`None`).
    pub multiplexer: Multiplexer,
}

impl Default for SixelOptions {
    fn default() -> Self {
        SixelOptions { max_colors: 256, dither: Dither::None, multiplexer: Multiplexer::None }
    }
}

/// When a kept palette counts as drifted: the sampled error has more than
/// doubled since the palette was built, or more than this share of samples
/// is far from every entry.
const POOR_SAMPLE_SHARE: f32 = 0.005;
/// "Far": an OKLab distance of 0.08, a clearly different colour.
const POOR_DISTANCE_SQUARED: f32 = 0.0064;

/// GNU screen drops DCS strings longer than this, so passthrough is split.
const SCREEN_CHUNK: usize = 256;

pub struct SixelEncoder {
    options: SixelOptions,
    palette: Option<Palette>,
    generation: u64,
    /// Mean squared error of the frame the palette was built from.
    baseline_error: f32,
    /// Palette index of every pixel of the region being encoded.
    indices: Vec<u8>,
    /// Per palette entry, the `(column, six-bit mask)` pairs of one band.
    band_entries: Vec<Vec<(u32, u8)>>,
    band_colors: Vec<u8>,
    in_band: [bool; 256],
    /// One image before multiplexer wrapping.
    image: Vec<u8>,
    /// Floyd-Steinberg error rows, three channels per pixel.
    error_rows: [Vec<i16>; 2],
}

impl SixelEncoder {
    pub fn new(options: SixelOptions) -> Self {
        let options = SixelOptions { max_colors: options.max_colors.clamp(2, 256), ..options };
        SixelEncoder {
            options,
            palette: None,
            generation: 0,
            baseline_error: 0.0,
            indices: Vec::new(),
            band_entries: vec![Vec::new(); 256],
            band_colors: Vec::with_capacity(256),
            in_band: [false; 256],
            image: Vec::new(),
            error_rows: [Vec::new(), Vec::new()],
        }
    }

    /// How many times a palette has been built; it stays the same while
    /// frames keep reusing one.
    pub fn palette_generation(&self) -> u64 {
        self.generation
    }

    /// The palette in use, as the sRGB colours the terminal shows.
    pub fn palette(&self) -> Vec<[u8; 3]> {
        self.palette.as_ref().map(|palette| palette.colors.clone()).unwrap_or_default()
    }

    /// Keeps the palette if it still fits the damaged content, else builds
    /// one from the whole frame.
    fn choose_palette(&mut self, frame: &Frame, damage: &[Rect]) {
        if let Some(palette) = &mut self.palette {
            let poor_above = POOR_DISTANCE_SQUARED.max(self.baseline_error * 4.0);
            let (error, poor_share) = palette.sample_error(frame, damage, poor_above);
            if error <= self.baseline_error * 2.0 + 1e-4 && poor_share <= POOR_SAMPLE_SHARE {
                return;
            }
        }
        let mut palette = Palette::build(frame, self.options.max_colors as usize);
        let (error, _) = palette.sample_error(frame, &[frame.bounds()], f32::MAX);
        self.baseline_error = error;
        self.palette = Some(palette);
        self.generation += 1;
    }

    /// Fills `indices` with the palette entry of each pixel in `rect`.
    fn map_region(&mut self, frame: &Frame, rect: Rect) -> [bool; 256] {
        let palette = self.palette.as_mut().expect("palette chosen before mapping");
        let (width, height) = (rect.width as usize, rect.height as usize);
        self.indices.clear();
        self.indices.resize(width * height, 0);
        let mut used = [false; 256];
        let (red, green, blue) = channel_offsets(frame.format);
        let row_of = |y: usize| {
            let start = (rect.y as usize + y) * frame.stride + rect.x as usize * 4;
            &frame.data[start..start + width * 4]
        };
        match self.options.dither {
            Dither::None => {
                for y in 0..height {
                    let row = row_of(y);
                    let out = &mut self.indices[y * width..(y + 1) * width];
                    let mut previous_pixel = [0u8; 3];
                    let mut previous_index = None;
                    for (pixel, slot) in row.chunks_exact(4).zip(out.iter_mut()) {
                        let rgb = [pixel[red], pixel[green], pixel[blue]];
                        let index = match previous_index {
                            Some(index) if rgb == previous_pixel => index,
                            _ => {
                                let index = palette.index_of(rgb);
                                previous_pixel = rgb;
                                previous_index = Some(index);
                                used[index as usize] = true;
                                index
                            }
                        };
                        *slot = index;
                    }
                }
            }
            Dither::Ordered => {
                // Offsets spanning roughly one palette step.
                let step = 255.0 / (palette.len() as f32).cbrt();
                let offsets: Vec<i16> =
                    BAYER_8X8.iter().map(|&level| ((level as f32 - 31.5) / 64.0 * step).round() as i16).collect();
                for y in 0..height {
                    let row = row_of(y);
                    let pattern_row = ((rect.y as usize + y) & 7) * 8;
                    for (x, pixel) in row.chunks_exact(4).enumerate() {
                        let offset = offsets[pattern_row + ((rect.x as usize + x) & 7)];
                        let shift = |value: u8| (value as i16 + offset).clamp(0, 255) as u8;
                        let index = palette.index_of([shift(pixel[red]), shift(pixel[green]), shift(pixel[blue])]);
                        used[index as usize] = true;
                        self.indices[y * width + x] = index;
                    }
                }
            }
            Dither::FloydSteinberg => {
                for errors in &mut self.error_rows {
                    errors.clear();
                    errors.resize((width + 2) * 3, 0);
                }
                for y in 0..height {
                    let row = row_of(y);
                    let [current, next] = &mut self.error_rows;
                    next.iter_mut().for_each(|value| *value = 0);
                    for (x, pixel) in row.chunks_exact(4).enumerate() {
                        let at = (x + 1) * 3;
                        let wanted = [
                            (pixel[red] as i16 + current[at] / 16).clamp(0, 255),
                            (pixel[green] as i16 + current[at + 1] / 16).clamp(0, 255),
                            (pixel[blue] as i16 + current[at + 2] / 16).clamp(0, 255),
                        ];
                        let index = palette.index_of([wanted[0] as u8, wanted[1] as u8, wanted[2] as u8]);
                        used[index as usize] = true;
                        self.indices[y * width + x] = index;
                        let shown = palette.colors[index as usize];
                        for channel in 0..3 {
                            let error = wanted[channel] - shown[channel] as i16;
                            current[at + 3 + channel] += error * 7;
                            next[at - 3 + channel] += error * 3;
                            next[at + channel] += error * 5;
                            next[at + 3 + channel] += error;
                        }
                    }
                    std::mem::swap(current, next);
                }
            }
        }
        used
    }

    /// Writes one Sixel image of the mapped region to `self.image`.
    fn write_image(&mut self, rect: Rect, used: &[bool; 256]) {
        let palette = self.palette.as_ref().expect("palette chosen before writing");
        let image = &mut self.image;
        let (width, height) = (rect.width as usize, rect.height as usize);
        image.clear();
        // P2=1: bits left at zero do not paint, so a short last band leaves
        // the rows below the image alone. Raster attributes give 1:1 pixels.
        image.extend_from_slice(b"\x1bP0;1;0q\"1;1;");
        push_number(image, width);
        image.push(b';');
        push_number(image, height);
        for (index, _) in used.iter().enumerate().filter(|(_, used)| **used) {
            let [red, green, blue] = palette.percents[index];
            image.push(b'#');
            push_number(image, index);
            image.extend_from_slice(b";2;");
            push_number(image, red as usize);
            image.push(b';');
            push_number(image, green as usize);
            image.push(b';');
            push_number(image, blue as usize);
        }

        let indices = &self.indices;
        for band_top in (0..height).step_by(6) {
            let rows = (height - band_top).min(6);
            let full_mask = ((1u16 << rows) - 1) as u8;
            for x in 0..width {
                let first = indices[band_top * width + x];
                let mut same = true;
                for row in 1..rows {
                    if indices[(band_top + row) * width + x] != first {
                        same = false;
                        break;
                    }
                }
                if same {
                    add_to_band(&mut self.band_entries, &mut self.band_colors, &mut self.in_band, first, x, full_mask);
                    continue;
                }
                let mut colors = [0u8; 6];
                let mut masks = [0u8; 6];
                let mut count = 0;
                for row in 0..rows {
                    let index = indices[(band_top + row) * width + x];
                    match colors[..count].iter().position(|&color| color == index) {
                        Some(found) => masks[found] |= 1 << row,
                        None => {
                            colors[count] = index;
                            masks[count] = 1 << row;
                            count += 1;
                        }
                    }
                }
                for which in 0..count {
                    add_to_band(
                        &mut self.band_entries,
                        &mut self.band_colors,
                        &mut self.in_band,
                        colors[which],
                        x,
                        masks[which],
                    );
                }
            }
            if band_top > 0 {
                image.push(b'-');
            }
            for (order, &color) in self.band_colors.iter().enumerate() {
                if order > 0 {
                    image.push(b'$');
                }
                image.push(b'#');
                push_number(image, color as usize);
                let entries = &mut self.band_entries[color as usize];
                let mut position = 0u32;
                let mut at = 0;
                while at < entries.len() {
                    let (x, mask) = entries[at];
                    if x > position {
                        push_run(image, b'?', (x - position) as usize);
                    }
                    let mut run = 1;
                    while at + run < entries.len() && entries[at + run] == (x + run as u32, mask) {
                        run += 1;
                    }
                    push_run(image, b'?' + mask, run);
                    position = x + run as u32;
                    at += run;
                }
                entries.clear();
                self.in_band[color as usize] = false;
            }
            self.band_colors.clear();
        }
        image.extend_from_slice(b"\x1b\\");
    }

    /// Appends `self.image` to `out`, wrapped for the multiplexer.
    fn emit_image(&self, out: &mut Vec<u8>) {
        match self.options.multiplexer {
            Multiplexer::None => out.extend_from_slice(&self.image),
            Multiplexer::Tmux => {
                out.extend_from_slice(b"\x1bPtmux;");
                for &byte in &self.image {
                    if byte == 0x1b {
                        out.push(0x1b);
                    }
                    out.push(byte);
                }
                out.extend_from_slice(b"\x1b\\");
            }
            Multiplexer::Screen => {
                // Each piece goes in its own DCS. A piece ends right after
                // any ESC of the image, so the image's own string terminator
                // never sits inside one of screen's strings.
                let mut start = 0;
                while start < self.image.len() {
                    let limit = (start + SCREEN_CHUNK).min(self.image.len());
                    let end = self.image[start..limit]
                        .iter()
                        .position(|&byte| byte == 0x1b)
                        .map(|offset| start + offset + 1)
                        .unwrap_or(limit);
                    out.extend_from_slice(b"\x1bP");
                    out.extend_from_slice(&self.image[start..end]);
                    out.extend_from_slice(b"\x1b\\");
                    start = end;
                }
            }
        }
    }
}

#[inline]
fn add_to_band(
    entries: &mut [Vec<(u32, u8)>],
    colors: &mut Vec<u8>,
    in_band: &mut [bool; 256],
    color: u8,
    x: usize,
    mask: u8,
) {
    if !in_band[color as usize] {
        in_band[color as usize] = true;
        colors.push(color);
    }
    entries[color as usize].push((x as u32, mask));
}

/// `count` copies of a Sixel character, with `!count` when that is shorter.
#[inline]
fn push_run(out: &mut Vec<u8>, character: u8, count: usize) {
    if count > 3 {
        out.push(b'!');
        push_number(out, count);
        out.push(character);
    } else {
        for _ in 0..count {
            out.push(character);
        }
    }
}

#[inline]
fn push_number(out: &mut Vec<u8>, mut value: usize) {
    let mut digits = [0u8; 20];
    let mut length = 0;
    loop {
        digits[length] = b'0' + (value % 10) as u8;
        length += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend(digits[..length].iter().rev());
}

const BAYER_8X8: [u8; 64] = [
    0, 32, 8, 40, 2, 34, 10, 42, 48, 16, 56, 24, 50, 18, 58, 26, 12, 44, 4, 36, 14, 46, 6, 38, 60, 28, 52, 20, 62,
    30, 54, 22, 3, 35, 11, 43, 1, 33, 9, 41, 51, 19, 59, 27, 49, 17, 57, 25, 15, 47, 7, 39, 13, 45, 5, 37, 63, 31,
    55, 23, 61, 29, 53, 21,
];

impl FrameEncoder for SixelEncoder {
    fn encode(&mut self, frame: &Frame, damage: &[Rect], cells: &CellMetrics, out: &mut Vec<u8>) {
        let regions: Vec<Rect> = damage
            .iter()
            .filter_map(|rect| {
                let right = (rect.x + rect.width).min(frame.width);
                let bottom = (rect.y + rect.height).min(frame.height);
                (rect.x < right && rect.y < bottom).then(|| Rect {
                    x: rect.x,
                    y: rect.y,
                    width: right - rect.x,
                    height: bottom - rect.y,
                })
            })
            .collect();
        if regions.is_empty() {
            return;
        }
        self.choose_palette(frame, &regions);
        for rect in regions {
            let used = self.map_region(frame, rect);
            self.write_image(rect, &used);
            out.extend_from_slice(cells.cursor_to(rect.x, rect.y).as_bytes());
            self.emit_image(out);
        }
    }

    fn reset(&mut self) {
        self.palette = None;
        self.baseline_error = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PixelFormat;

    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];

    /// RGBA bytes for a `width` x `height` frame coloured by `paint(x, y)`.
    fn pixels(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let [red, green, blue] = paint(x, y);
                data.extend_from_slice(&[red, green, blue, 255]);
            }
        }
        data
    }

    fn one_cell(width: u32, height: u32) -> CellMetrics {
        CellMetrics { cell_width: width, cell_height: height, columns: 1, rows: 1, origin_column: 0, origin_row: 0 }
    }

    fn encode_all(encoder: &mut SixelEncoder, width: u32, height: u32, data: &[u8], cells: &CellMetrics) -> String {
        let frame = Frame::packed(width, height, PixelFormat::Rgba8, data);
        let mut out = Vec::new();
        encoder.encode(&frame, &[frame.bounds()], cells, &mut out);
        String::from_utf8(out).unwrap()
    }

    fn encode_once(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 3]) -> String {
        let data = pixels(width, height, paint);
        encode_all(&mut SixelEncoder::new(SixelOptions::default()), width, height, &data, &one_cell(width, height))
    }

    #[test]
    fn two_colours_each_get_a_register_and_a_pass_over_the_band() {
        let bytes = encode_once(2, 6, |x, _| if x == 0 { RED } else { BLUE });
        assert_eq!(bytes, "\x1b[1;1H\x1bP0;1;0q\"1;1;2;6#0;2;100;0;0#1;2;0;0;100#0~$#1?~\x1b\\");
    }

    #[test]
    fn runs_longer_than_three_are_run_length_encoded() {
        assert_eq!(encode_once(10, 6, |_, _| WHITE), "\x1b[1;1H\x1bP0;1;0q\"1;1;10;6#0;2;100;100;100#0!10~\x1b\\");
        assert_eq!(encode_once(3, 6, |_, _| WHITE), "\x1b[1;1H\x1bP0;1;0q\"1;1;3;6#0;2;100;100;100#0~~~\x1b\\");
    }

    #[test]
    fn bands_of_six_rows_are_separated_by_a_graphics_new_line() {
        let bytes = encode_once(1, 12, |_, y| if y < 6 { RED } else { BLUE });
        assert_eq!(bytes, "\x1b[1;1H\x1bP0;1;0q\"1;1;1;12#0;2;100;0;0#1;2;0;0;100#0~-#1~\x1b\\");
    }

    #[test]
    fn a_short_last_band_sets_only_the_rows_it_has() {
        let bytes = encode_once(1, 8, |_, _| WHITE);
        assert_eq!(bytes, "\x1b[1;1H\x1bP0;1;0q\"1;1;1;8#0;2;100;100;100#0~-#0B\x1b\\");
    }

    #[test]
    fn colours_sharing_a_column_split_its_six_bits() {
        let bytes = encode_once(1, 6, |_, y| if y % 2 == 0 { RED } else { BLUE });
        assert_eq!(bytes, "\x1b[1;1H\x1bP0;1;0q\"1;1;1;6#0;2;100;0;0#1;2;0;0;100#0T$#1i\x1b\\");
    }

    #[test]
    fn only_the_damaged_cell_is_drawn_at_its_own_position() {
        let cells = CellMetrics { cell_width: 2, cell_height: 6, columns: 2, rows: 1, origin_column: 3, origin_row: 2 };
        let mut encoder = SixelEncoder::new(SixelOptions::default());
        let before = pixels(4, 6, |x, _| if x < 2 { RED } else { BLUE });
        encode_all(&mut encoder, 4, 6, &before, &cells);

        let after = pixels(4, 6, |_, _| RED);
        let frame = Frame::packed(4, 6, PixelFormat::Rgba8, &after);
        let mut out = Vec::new();
        encoder.encode(&frame, &[Rect { x: 2, y: 0, width: 2, height: 6 }], &cells, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[3;5H\x1bP0;1;0q\"1;1;2;6#0;2;100;0;0#0~~\x1b\\");
    }

    #[test]
    fn no_damage_means_no_bytes() {
        let data = pixels(2, 6, |_, _| WHITE);
        let frame = Frame::packed(2, 6, PixelFormat::Rgba8, &data);
        let mut out = Vec::new();
        SixelEncoder::new(SixelOptions::default()).encode(&frame, &[], &one_cell(2, 6), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn bgra_frames_encode_the_same_colours() {
        let data = pixels(1, 6, |_, _| [0, 0, 255]); // read as BGRA this is red
        let frame = Frame::packed(1, 6, PixelFormat::Bgra8, &data);
        let mut out = Vec::new();
        SixelEncoder::new(SixelOptions::default()).encode(&frame, &[frame.bounds()], &one_cell(1, 6), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[1;1H\x1bP0;1;0q\"1;1;1;6#0;2;100;0;0#0~\x1b\\");
    }

    #[test]
    fn tmux_passthrough_wraps_the_image_and_doubles_its_escapes() {
        let data = pixels(1, 6, |_, _| WHITE);
        let options = SixelOptions { multiplexer: Multiplexer::Tmux, ..SixelOptions::default() };
        let bytes = encode_all(&mut SixelEncoder::new(options), 1, 6, &data, &one_cell(1, 6));
        assert_eq!(
            bytes,
            "\x1b[1;1H\x1bPtmux;\x1b\x1bP0;1;0q\"1;1;1;6#0;2;100;100;100#0~\x1b\x1b\\\x1b\\"
        );
    }

    #[test]
    fn the_palette_is_reused_while_content_stays_similar_and_rebuilt_when_it_drifts() {
        let cells = one_cell(64, 60);
        let mut encoder = SixelEncoder::new(SixelOptions { max_colors: 16, ..SixelOptions::default() });
        let blues = pixels(64, 60, |x, y| [0, (x * 2) as u8, 128 + y as u8]);
        encode_all(&mut encoder, 64, 60, &blues, &cells);
        assert_eq!(encoder.palette_generation(), 1);

        // The same gradient nudged by one level: same palette.
        let nudged = pixels(64, 60, |x, y| [1, (x * 2) as u8, 129 + y as u8]);
        encode_all(&mut encoder, 64, 60, &nudged, &cells);
        assert_eq!(encoder.palette_generation(), 1);

        // Reds the palette has nothing near: rebuilt.
        let reds = pixels(64, 60, |x, y| [200 + (x / 2) as u8, y as u8, 0]);
        encode_all(&mut encoder, 64, 60, &reds, &cells);
        assert_eq!(encoder.palette_generation(), 2);

        encoder.reset();
        encode_all(&mut encoder, 64, 60, &reds, &cells);
        assert_eq!(encoder.palette_generation(), 3);
    }

    #[test]
    fn the_palette_never_exceeds_max_colors() {
        let data = pixels(64, 64, |x, y| [(x * 4) as u8, (y * 4) as u8, ((x + y) * 2) as u8]);
        for max_colors in [2u16, 16, 256] {
            let mut encoder = SixelEncoder::new(SixelOptions { max_colors, ..SixelOptions::default() });
            let bytes = encode_all(&mut encoder, 64, 64, &data, &one_cell(64, 64));
            assert!(encoder.palette().len() <= max_colors as usize);
            assert!(!encoder.palette().is_empty());
            let definitions = bytes
                .split('#')
                .filter(|part| part.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(";2;"))
                .count();
            assert!(definitions <= max_colors as usize, "{definitions} > {max_colors}");
        }
    }
}
