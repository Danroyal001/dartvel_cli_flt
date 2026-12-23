//! Cell output: frames drawn with block characters, for terminals with no
//! pixel graphics at all. Each terminal cell shows a 1x2 (half-block), 2x3
//! (sextant) or 2x4 (octant) pattern in two colours.

//! Cell output: frames drawn with block characters, for terminals with no
//! pixel graphics at all. Each terminal cell shows a 1x2 (half-block), 2x3
//! (sextant) or 2x4 (octant) pattern in two colours, chosen per cell to
//! minimise the perceptual (OKLab) error. Only cells whose glyph or colours
//! changed since the last frame are sent again.

use crate::color::{linear_table, nearest_xterm_16, nearest_xterm_256, NearestColorCache, Oklab};
use crate::frame::{CellMetrics, CellShape, ColorDepth, Frame, FrameEncoder, Rect};

/// Marks a colour the glyph does not show (a space has no foreground).
const NO_COLOR: u32 = u32::MAX;

/// What one cell shows, in canonical form: the last sub-cell is always in
/// the background, and a cell of one colour is pattern 0 on its background.
/// Colours are packed RGB (truecolor) or palette indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellState {
    pattern: u8,
    foreground: u32,
    background: u32,
}

pub struct CellEncoder {
    shape: CellShape,
    depth: ColorDepth,
    /// What each cell of the terminal area shows; `None` until drawn.
    grid: Vec<Option<CellState>>,
    grid_columns: usize,
    grid_rows: usize,
    foreground_cache: NearestColorCache,
    background_cache: NearestColorCache,
}

impl CellEncoder {
    pub fn new(shape: CellShape, depth: ColorDepth) -> Self {
        CellEncoder {
            shape,
            depth,
            grid: Vec::new(),
            grid_columns: 0,
            grid_rows: 0,
            foreground_cache: NearestColorCache::new(),
            background_cache: NearestColorCache::new(),
        }
    }

    fn foreground_code(&mut self, rgb: [u8; 3]) -> u32 {
        match self.depth {
            ColorDepth::TrueColor => pack(rgb),
            ColorDepth::Ansi256 => self.foreground_cache.lookup(rgb, nearest_xterm_256) as u32,
            ColorDepth::Ansi16 { .. } => self.foreground_cache.lookup(rgb, |rgb| nearest_xterm_16(rgb, 16)) as u32,
        }
    }

    fn background_code(&mut self, rgb: [u8; 3]) -> u32 {
        match self.depth {
            ColorDepth::TrueColor => pack(rgb),
            ColorDepth::Ansi256 => self.background_cache.lookup(rgb, nearest_xterm_256) as u32,
            ColorDepth::Ansi16 { bright_backgrounds } => {
                let limit = if bright_backgrounds { 16 } else { 8 };
                self.background_cache.lookup(rgb, |rgb| nearest_xterm_16(rgb, limit)) as u32
            }
        }
    }

    /// Whether `code`, a foreground colour, can also be a background.
    fn usable_as_background(&self, code: u32) -> bool {
        !matches!(self.depth, ColorDepth::Ansi16 { bright_backgrounds: false }) || code < 8
    }

    fn cell_state(&mut self, sub_cells: &[[u8; 3]]) -> CellState {
        let first = sub_cells[0];
        if sub_cells.iter().all(|rgb| *rgb == first) {
            return CellState { pattern: 0, foreground: NO_COLOR, background: self.background_code(first) };
        }
        let (pattern, foreground, background) = fit_two_colors(sub_cells);
        let foreground = self.foreground_code(foreground);
        let background = self.background_code(background);
        if pattern == 0 || foreground == background {
            return CellState { pattern: 0, foreground: NO_COLOR, background };
        }
        CellState { pattern, foreground, background }
    }
}

#[inline]
fn pack(rgb: [u8; 3]) -> u32 {
    (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32
}

/// Writes cells, remembering the cursor and colours already set so it only
/// sends what differs.
struct CellWriter<'a> {
    out: &'a mut Vec<u8>,
    depth: ColorDepth,
    cursor: Option<(usize, usize)>,
    foreground: u32,
    background: u32,
    colors_set: bool,
}

impl CellWriter<'_> {
    fn push_color(&mut self, code: u32, background: bool) {
        let out = &mut *self.out;
        match self.depth {
            ColorDepth::TrueColor => {
                out.extend_from_slice(if background { b"48;2;" } else { b"38;2;" });
                push_number(out, code >> 16);
                out.push(b';');
                push_number(out, code >> 8 & 0xff);
                out.push(b';');
                push_number(out, code & 0xff);
            }
            ColorDepth::Ansi256 => {
                out.extend_from_slice(if background { b"48;5;" } else { b"38;5;" });
                push_number(out, code);
            }
            ColorDepth::Ansi16 { .. } => {
                let base = match (background, code < 8) {
                    (false, true) => 30,
                    (false, false) => 90 - 8,
                    (true, true) => 40,
                    (true, false) => 100 - 8,
                };
                push_number(out, base + code);
            }
        }
    }

    fn draw(&mut self, cells: &CellMetrics, column: usize, row: usize, pattern: u8, foreground: u32, background: u32, glyph: char) {
        if self.cursor != Some((column, row)) {
            self.out.extend_from_slice(
                cells.cursor_to(column as u32 * cells.cell_width, row as u32 * cells.cell_height).as_bytes(),
            );
        }
        let full = glyph == '█';
        let set_foreground = pattern != 0 && foreground != self.foreground;
        let set_background = !full && background != self.background;
        if set_foreground || set_background {
            self.out.extend_from_slice(b"\x1b[");
            if set_foreground {
                self.push_color(foreground, false);
                self.foreground = foreground;
            }
            if set_background {
                if set_foreground {
                    self.out.push(b';');
                }
                self.push_color(background, true);
                self.background = background;
            }
            self.out.push(b'm');
            self.colors_set = true;
        }
        let mut utf8 = [0u8; 4];
        self.out.extend_from_slice(glyph.encode_utf8(&mut utf8).as_bytes());
        self.cursor = Some((column + 1, row));
    }
}

fn push_number(out: &mut Vec<u8>, mut value: u32) {
    let mut digits = [0u8; 10];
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

impl FrameEncoder for CellEncoder {
    fn encode(&mut self, frame: &Frame, damage: &[Rect], cells: &CellMetrics, out: &mut Vec<u8>) {
        let (across, down) = self.shape.grid();
        debug_assert_eq!((cells.cell_width, cells.cell_height), (across, down), "one frame pixel per sub-cell");
        let (columns, rows) = (cells.columns as usize, cells.rows as usize);
        if (columns, rows) != (self.grid_columns, self.grid_rows) {
            self.grid = vec![None; columns * rows];
            self.grid_columns = columns;
            self.grid_rows = rows;
        }
        if frame.width == 0 || frame.height == 0 {
            return;
        }
        let full_pattern = ((1u16 << (across * down)) - 1) as u8;
        let mut writer = CellWriter {
            out,
            depth: self.depth,
            cursor: None,
            foreground: NO_COLOR,
            background: NO_COLOR,
            colors_set: false,
        };
        let mut sub_cells = [[0u8; 3]; 8];
        let sub_cell_count = (across * down) as usize;
        for rect in damage {
            if rect.is_empty() {
                continue;
            }
            let first_column = (rect.x / across) as usize;
            let end_column = ((rect.x + rect.width).div_ceil(across) as usize).min(columns);
            let first_row = (rect.y / down) as usize;
            let end_row = ((rect.y + rect.height).div_ceil(down) as usize).min(rows);
            for row in first_row..end_row {
                for column in first_column..end_column {
                    for sub_y in 0..down {
                        let y = (row as u32 * down + sub_y).min(frame.height - 1);
                        for sub_x in 0..across {
                            let x = (column as u32 * across + sub_x).min(frame.width - 1);
                            sub_cells[(sub_y * across + sub_x) as usize] = frame.rgb(x, y);
                        }
                    }
                    let state = self.cell_state(&sub_cells[..sub_cell_count]);
                    let slot = row * columns + column;
                    if self.grid[slot] == Some(state) {
                        continue;
                    }
                    self.grid[slot] = Some(state);

                    // Draw the canonical form or its complement (pattern
                    // inverted, colours swapped), whichever needs fewer
                    // colour changes; on a tie the one with less foreground.
                    let canonical = (state.pattern, state.foreground, state.background);
                    let complement_foreground = if state.pattern == 0 { state.background } else { state.background };
                    let complement = (!state.pattern & full_pattern, complement_foreground, state.foreground);
                    let cost = |(pattern, foreground, background): (u8, u32, u32)| {
                        let needs_foreground = pattern != 0 && foreground != writer.foreground;
                        let needs_background = pattern != full_pattern && background != writer.background;
                        (needs_foreground as u32 + needs_background as u32, pattern.count_ones(), pattern & 1 == 0)
                    };
                    let complement_allowed = state.pattern == 0 || self.usable_as_background(state.foreground);
                    let (pattern, foreground, background) =
                        if complement_allowed && cost(complement) < cost(canonical) { complement } else { canonical };
                    writer.draw(cells, column, row, pattern, foreground, background, glyph(self.shape, pattern));
                }
            }
        }
        if writer.colors_set {
            writer.out.extend_from_slice(b"\x1b[0m");
        }
    }

    fn reset(&mut self) {
        self.grid.iter_mut().for_each(|cell| *cell = None);
    }
}

/// Every 2x4 pattern's glyph. Bit `i` is octant `i + 1` in Unicode's
/// numbering (rows top to bottom, left then right). 230 patterns are in the
/// Unicode 16 octant block (U+1CD00..U+1CDE5); the other 26 already existed
/// as spaces, half and quarter blocks, quadrants and one-quarter blocks.
/// Generated from UnicodeData.txt 16.0.0.
const OCTANT_GLYPHS: [u32; 256] = [
    0x0020, 0x1CEA8, 0x1CEAB, 0x1FB82, 0x1CD00, 0x2598, 0x1CD01, 0x1CD02,
    0x1CD03, 0x1CD04, 0x259D, 0x1CD05, 0x1CD06, 0x1CD07, 0x1CD08, 0x2580,
    0x1CD09, 0x1CD0A, 0x1CD0B, 0x1CD0C, 0x1FBE6, 0x1CD0D, 0x1CD0E, 0x1CD0F,
    0x1CD10, 0x1CD11, 0x1CD12, 0x1CD13, 0x1CD14, 0x1CD15, 0x1CD16, 0x1CD17,
    0x1CD18, 0x1CD19, 0x1CD1A, 0x1CD1B, 0x1CD1C, 0x1CD1D, 0x1CD1E, 0x1CD1F,
    0x1FBE7, 0x1CD20, 0x1CD21, 0x1CD22, 0x1CD23, 0x1CD24, 0x1CD25, 0x1CD26,
    0x1CD27, 0x1CD28, 0x1CD29, 0x1CD2A, 0x1CD2B, 0x1CD2C, 0x1CD2D, 0x1CD2E,
    0x1CD2F, 0x1CD30, 0x1CD31, 0x1CD32, 0x1CD33, 0x1CD34, 0x1CD35, 0x1FB85,
    0x1CEA3, 0x1CD36, 0x1CD37, 0x1CD38, 0x1CD39, 0x1CD3A, 0x1CD3B, 0x1CD3C,
    0x1CD3D, 0x1CD3E, 0x1CD3F, 0x1CD40, 0x1CD41, 0x1CD42, 0x1CD43, 0x1CD44,
    0x2596, 0x1CD45, 0x1CD46, 0x1CD47, 0x1CD48, 0x258C, 0x1CD49, 0x1CD4A,
    0x1CD4B, 0x1CD4C, 0x259E, 0x1CD4D, 0x1CD4E, 0x1CD4F, 0x1CD50, 0x259B,
    0x1CD51, 0x1CD52, 0x1CD53, 0x1CD54, 0x1CD55, 0x1CD56, 0x1CD57, 0x1CD58,
    0x1CD59, 0x1CD5A, 0x1CD5B, 0x1CD5C, 0x1CD5D, 0x1CD5E, 0x1CD5F, 0x1CD60,
    0x1CD61, 0x1CD62, 0x1CD63, 0x1CD64, 0x1CD65, 0x1CD66, 0x1CD67, 0x1CD68,
    0x1CD69, 0x1CD6A, 0x1CD6B, 0x1CD6C, 0x1CD6D, 0x1CD6E, 0x1CD6F, 0x1CD70,
    0x1CEA0, 0x1CD71, 0x1CD72, 0x1CD73, 0x1CD74, 0x1CD75, 0x1CD76, 0x1CD77,
    0x1CD78, 0x1CD79, 0x1CD7A, 0x1CD7B, 0x1CD7C, 0x1CD7D, 0x1CD7E, 0x1CD7F,
    0x1CD80, 0x1CD81, 0x1CD82, 0x1CD83, 0x1CD84, 0x1CD85, 0x1CD86, 0x1CD87,
    0x1CD88, 0x1CD89, 0x1CD8A, 0x1CD8B, 0x1CD8C, 0x1CD8D, 0x1CD8E, 0x1CD8F,
    0x2597, 0x1CD90, 0x1CD91, 0x1CD92, 0x1CD93, 0x259A, 0x1CD94, 0x1CD95,
    0x1CD96, 0x1CD97, 0x2590, 0x1CD98, 0x1CD99, 0x1CD9A, 0x1CD9B, 0x259C,
    0x1CD9C, 0x1CD9D, 0x1CD9E, 0x1CD9F, 0x1CDA0, 0x1CDA1, 0x1CDA2, 0x1CDA3,
    0x1CDA4, 0x1CDA5, 0x1CDA6, 0x1CDA7, 0x1CDA8, 0x1CDA9, 0x1CDAA, 0x1CDAB,
    0x2582, 0x1CDAC, 0x1CDAD, 0x1CDAE, 0x1CDAF, 0x1CDB0, 0x1CDB1, 0x1CDB2,
    0x1CDB3, 0x1CDB4, 0x1CDB5, 0x1CDB6, 0x1CDB7, 0x1CDB8, 0x1CDB9, 0x1CDBA,
    0x1CDBB, 0x1CDBC, 0x1CDBD, 0x1CDBE, 0x1CDBF, 0x1CDC0, 0x1CDC1, 0x1CDC2,
    0x1CDC3, 0x1CDC4, 0x1CDC5, 0x1CDC6, 0x1CDC7, 0x1CDC8, 0x1CDC9, 0x1CDCA,
    0x1CDCB, 0x1CDCC, 0x1CDCD, 0x1CDCE, 0x1CDCF, 0x1CDD0, 0x1CDD1, 0x1CDD2,
    0x1CDD3, 0x1CDD4, 0x1CDD5, 0x1CDD6, 0x1CDD7, 0x1CDD8, 0x1CDD9, 0x1CDDA,
    0x2584, 0x1CDDB, 0x1CDDC, 0x1CDDD, 0x1CDDE, 0x2599, 0x1CDDF, 0x1CDE0,
    0x1CDE1, 0x1CDE2, 0x259F, 0x1CDE3, 0x2586, 0x1CDE4, 0x1CDE5, 0x2588,
];

/// The glyph showing `pattern` for `shape`: bit `i` set means sub-cell `i`
/// (row by row, left to right) is in the foreground colour.
pub fn glyph(shape: CellShape, pattern: u8) -> char {
    match shape {
        CellShape::HalfBlock => [' ', '▀', '▄', '█'][(pattern & 3) as usize],
        CellShape::Sextant => match pattern & 63 {
            0 => ' ',
            63 => '█',
            21 => '▌',
            42 => '▐',
            // U+1FB00 is pattern 1; the two half blocks are left out.
            other => {
                let skipped = (other > 21) as u32 + (other > 42) as u32;
                char::from_u32(0x1FB00 + other as u32 - 1 - skipped).unwrap()
            }
        },
        CellShape::Octant => char::from_u32(OCTANT_GLYPHS[pattern as usize]).unwrap(),
    }
}

/// The best two-colour approximation of a cell: the foreground pattern and
/// the two colours, minimising squared OKLab error. The last sub-cell is
/// always background.
///
/// Every split is tried (at most 128, for octants), in Gray-code order so
/// each step moves one sub-cell between the sides. With each side's colour
/// its mean, the error of a split is the total spread minus
/// `|sum_fg|^2 / n_fg + |sum_bg|^2 / n_bg`, so maximising that is enough.
pub(crate) fn fit_two_colors(sub_cells: &[[u8; 3]]) -> (u8, [u8; 3], [u8; 3]) {
    let count = sub_cells.len();
    let table = linear_table();
    let mut colors = [[0f32; 3]; 8];
    let mut total = [0f32; 3];
    for (color, rgb) in colors.iter_mut().zip(sub_cells) {
        let lab = Oklab::from_srgb_with(table, *rgb);
        *color = [lab.lightness, lab.green_red, lab.blue_yellow];
        for channel in 0..3 {
            total[channel] += color[channel];
        }
    }
    let norm = |vector: [f32; 3]| vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2];
    let mut best_pattern = 0u8;
    let mut best_score = norm(total) / count as f32;
    let mut pattern = 0u8;
    let mut foreground_sum = [0f32; 3];
    let mut foreground_count = 0usize;
    for step in 1u32..1 << (count - 1) {
        let bit = step.trailing_zeros() as usize;
        pattern ^= 1 << bit;
        let sign = if pattern >> bit & 1 == 1 {
            foreground_count += 1;
            1.0
        } else {
            foreground_count -= 1;
            -1.0
        };
        for channel in 0..3 {
            foreground_sum[channel] += sign * colors[bit][channel];
        }
        if foreground_count == 0 {
            continue;
        }
        let background_sum = [
            total[0] - foreground_sum[0],
            total[1] - foreground_sum[1],
            total[2] - foreground_sum[2],
        ];
        let score = norm(foreground_sum) / foreground_count as f32
            + norm(background_sum) / (count - foreground_count) as f32;
        if score > best_score {
            best_score = score;
            best_pattern = pattern;
        }
    }

    let side_color = |in_foreground: bool| {
        let members: Vec<usize> = (0..count).filter(|index| (best_pattern >> index & 1 == 1) == in_foreground).collect();
        let Some(&first) = members.first() else {
            return sub_cells[count - 1];
        };
        if members.iter().all(|&index| sub_cells[index] == sub_cells[first]) {
            return sub_cells[first];
        }
        let mut mean = [0f32; 3];
        for &index in &members {
            for channel in 0..3 {
                mean[channel] += colors[index][channel];
            }
        }
        let scale = 1.0 / members.len() as f32;
        Oklab { lightness: mean[0] * scale, green_red: mean[1] * scale, blue_yellow: mean[2] * scale }.to_srgb()
    };
    (best_pattern, side_color(true), side_color(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Oklab;
    use crate::frame::PixelFormat;

    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];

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

    fn metrics(shape: CellShape, columns: u16, rows: u16) -> CellMetrics {
        let (cell_width, cell_height) = shape.grid();
        CellMetrics { cell_width, cell_height, columns, rows, origin_column: 0, origin_row: 0 }
    }

    fn encode_with(
        encoder: &mut CellEncoder,
        shape: CellShape,
        columns: u16,
        rows: u16,
        paint: impl Fn(u32, u32) -> [u8; 3],
    ) -> String {
        let (across, down) = shape.grid();
        let (width, height) = (columns as u32 * across, rows as u32 * down);
        let data = pixels(width, height, paint);
        let frame = Frame::packed(width, height, PixelFormat::Rgba8, &data);
        let mut out = Vec::new();
        encoder.encode(&frame, &[frame.bounds()], &metrics(shape, columns, rows), &mut out);
        String::from_utf8(out).unwrap()
    }

    fn encode_once(shape: CellShape, depth: ColorDepth, columns: u16, paint: impl Fn(u32, u32) -> [u8; 3]) -> String {
        encode_with(&mut CellEncoder::new(shape, depth), shape, columns, 1, paint)
    }

    #[test]
    fn a_half_block_cell_shows_its_top_in_the_foreground() {
        let bytes = encode_once(CellShape::HalfBlock, ColorDepth::TrueColor, 1, |_, y| if y == 0 { RED } else { BLUE });
        assert_eq!(bytes, "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m▀\x1b[0m");
    }

    #[test]
    fn a_flat_cell_is_a_space_on_its_background() {
        let bytes = encode_once(CellShape::HalfBlock, ColorDepth::TrueColor, 1, |_, _| WHITE);
        assert_eq!(bytes, "\x1b[1;1H\x1b[48;2;255;255;255m \x1b[0m");
    }

    #[test]
    fn neighbouring_cells_share_one_cursor_move_and_one_colour_change() {
        let bytes = encode_once(CellShape::HalfBlock, ColorDepth::TrueColor, 2, |_, y| if y == 0 { RED } else { BLUE });
        assert_eq!(bytes, "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m▀▀\x1b[0m");
    }

    #[test]
    fn the_lower_half_block_avoids_swapping_colours() {
        let bytes = encode_once(CellShape::HalfBlock, ColorDepth::TrueColor, 2, |x, y| {
            if (x == 0) == (y == 0) { RED } else { BLUE }
        });
        assert_eq!(bytes, "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m▀▄\x1b[0m");
    }

    #[test]
    fn only_cells_that_changed_are_sent_again() {
        let shape = CellShape::HalfBlock;
        let mut encoder = CellEncoder::new(shape, ColorDepth::TrueColor);
        let stripes = |_: u32, y: u32| if y == 0 { RED } else { BLUE };
        encode_with(&mut encoder, shape, 3, 1, stripes);
        assert_eq!(encode_with(&mut encoder, shape, 3, 1, stripes), "");
        let middle_white = |x: u32, y: u32| if x == 1 { WHITE } else { stripes(x, y) };
        assert_eq!(encode_with(&mut encoder, shape, 3, 1, middle_white), "\x1b[1;2H\x1b[48;2;255;255;255m \x1b[0m");
        encoder.reset();
        assert_eq!(
            encode_with(&mut encoder, shape, 3, 1, middle_white),
            "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m▀\x1b[48;2;255;255;255m \x1b[48;2;0;0;255m▀\x1b[0m"
        );
    }

    #[test]
    fn damage_limits_what_is_looked_at_and_the_cursor_counts_from_the_origin() {
        let shape = CellShape::HalfBlock;
        let mut encoder = CellEncoder::new(shape, ColorDepth::TrueColor);
        let data = pixels(3, 4, |_, _| WHITE);
        let frame = Frame::packed(3, 4, PixelFormat::Rgba8, &data);
        let cells = CellMetrics { origin_column: 4, origin_row: 1, ..metrics(shape, 3, 2) };
        let mut out = Vec::new();
        encoder.encode(&frame, &[Rect { x: 2, y: 2, width: 1, height: 2 }], &cells, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[3;7H\x1b[48;2;255;255;255m \x1b[0m");
    }

    #[test]
    fn sextants_use_the_legacy_computing_block() {
        let corner = encode_once(CellShape::Sextant, ColorDepth::TrueColor, 1, |x, y| if x == 0 && y == 0 { RED } else { BLUE });
        assert_eq!(corner, "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m\u{1FB00}\x1b[0m");
        let left = encode_once(CellShape::Sextant, ColorDepth::TrueColor, 1, |x, _| if x == 0 { RED } else { BLUE });
        assert_eq!(left, "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m▌\x1b[0m");
    }

    #[test]
    fn octants_use_the_unicode_16_block() {
        let third = encode_once(CellShape::Octant, ColorDepth::TrueColor, 1, |x, y| if x == 0 && y == 1 { RED } else { BLUE });
        assert_eq!(third, "\x1b[1;1H\x1b[38;2;255;0;0;48;2;0;0;255m\u{1CD00}\x1b[0m");
    }

    #[test]
    fn glyph_tables_cover_every_pattern_once() {
        for (shape, count) in [(CellShape::HalfBlock, 4usize), (CellShape::Sextant, 64), (CellShape::Octant, 256)] {
            let glyphs: std::collections::HashSet<char> = (0..count).map(|pattern| glyph(shape, pattern as u8)).collect();
            assert_eq!(glyphs.len(), count, "{shape:?}");
            assert_eq!(glyph(shape, 0), ' ');
            assert_eq!(glyph(shape, (count - 1) as u8), '█');
        }
        assert_eq!(glyph(CellShape::HalfBlock, 1), '▀');
        assert_eq!(glyph(CellShape::HalfBlock, 2), '▄');
        assert_eq!(glyph(CellShape::Sextant, 62), '\u{1FB3B}'); // BLOCK SEXTANT-23456
        assert_eq!(glyph(CellShape::Sextant, 42), '▐');
        assert_eq!(glyph(CellShape::Octant, 0b0000_0001), '\u{1CEA8}'); // LEFT HALF UPPER ONE QUARTER BLOCK
        assert_eq!(glyph(CellShape::Octant, 0b0000_0110), '\u{1CD01}'); // BLOCK OCTANT-23
        assert_eq!(glyph(CellShape::Octant, 0b0001_0100), '\u{1FBE6}'); // MIDDLE LEFT ONE QUARTER BLOCK
        assert_eq!(glyph(CellShape::Octant, 0b1010_0101), '▚');
        assert_eq!(glyph(CellShape::Octant, 0b1111_1110), '\u{1CDE5}'); // BLOCK OCTANT-2345678
    }

    #[test]
    fn the_256_colour_palette_is_used_without_truecolor() {
        let bytes = encode_once(CellShape::HalfBlock, ColorDepth::Ansi256, 1, |_, y| if y == 0 { RED } else { BLUE });
        assert_eq!(bytes, "\x1b[1;1H\x1b[38;5;196;48;5;21m▀\x1b[0m");
    }

    #[test]
    fn sixteen_colours_use_bright_backgrounds_only_when_the_terminal_has_them() {
        let paint = |_: u32, y: u32| if y == 0 { RED } else { WHITE };
        let bright = encode_once(CellShape::HalfBlock, ColorDepth::Ansi16 { bright_backgrounds: true }, 1, paint);
        assert_eq!(bright, "\x1b[1;1H\x1b[91;107m▀\x1b[0m");
        let plain = encode_once(CellShape::HalfBlock, ColorDepth::Ansi16 { bright_backgrounds: false }, 1, paint);
        assert_eq!(plain, "\x1b[1;1H\x1b[91;47m▀\x1b[0m");
    }

    fn squared_error(sub_cells: &[[u8; 3]], pattern: u8, foreground: [u8; 3], background: [u8; 3]) -> f32 {
        let (foreground, background) = (Oklab::from_srgb(foreground), Oklab::from_srgb(background));
        sub_cells
            .iter()
            .enumerate()
            .map(|(index, rgb)| {
                let target = if pattern >> index & 1 == 1 { foreground } else { background };
                Oklab::from_srgb(*rgb).distance_squared(&target)
            })
            .sum()
    }

    #[test]
    fn the_two_colours_chosen_minimise_the_error_over_every_split() {
        let mut seed = 12345u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        for sub_cell_count in [2usize, 6, 8] {
            for _ in 0..200 {
                let sub_cells: Vec<[u8; 3]> = (0..sub_cell_count).map(|_| [next(), next(), next()]).collect();
                let (pattern, foreground, background) = fit_two_colors(&sub_cells);
                assert_eq!(pattern >> (sub_cell_count - 1) & 1, 0, "last sub-cell is background");
                let chosen = squared_error(&sub_cells, pattern, foreground, background);
                // Brute force: every split, each side its OKLab mean.
                let best = (0..1u32 << (sub_cell_count - 1))
                    .map(|split| {
                        let mean = |side: u32| {
                            let members: Vec<Oklab> = (0..sub_cell_count)
                                .filter(|index| (split >> index & 1) == side)
                                .map(|index| Oklab::from_srgb(sub_cells[index]))
                                .collect();
                            if members.is_empty() {
                                return [0, 0, 0];
                            }
                            let count = members.len() as f32;
                            Oklab {
                                lightness: members.iter().map(|c| c.lightness).sum::<f32>() / count,
                                green_red: members.iter().map(|c| c.green_red).sum::<f32>() / count,
                                blue_yellow: members.iter().map(|c| c.blue_yellow).sum::<f32>() / count,
                            }
                            .to_srgb()
                        };
                        squared_error(&sub_cells, split as u8, mean(1), mean(0))
                    })
                    .fold(f32::MAX, f32::min);
                assert!(chosen <= best * 1.01 + 1e-4, "{sub_cells:?}: chose {chosen}, best {best}");
            }
        }
    }
}
