//! Deterministic test images, shared by the round-trip tests and the
//! benchmarks: one that looks like an application UI, one like a photo.

/// RGBA bytes, rows packed.
pub struct TestImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl TestImage {
    pub fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let at = (y * self.width + x) as usize * 4;
        [self.data[at], self.data[at + 1], self.data[at + 2]]
    }
}

fn blend(under: [u8; 3], over: [u8; 3], coverage: f32) -> [u8; 3] {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * coverage).round() as u8;
    [mix(under[0], over[0]), mix(under[1], over[1]), mix(under[2], over[2])]
}

/// A cheap integer hash, for repeatable "randomness".
fn hash(x: u32, y: u32, salt: u32) -> u32 {
    let mut value = x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263) ^ salt.wrapping_mul(2_147_483_647);
    value = (value ^ (value >> 13)).wrapping_mul(1_274_126_177);
    value ^ (value >> 16)
}

/// An app screen: title bar with a gradient, a sidebar, cards with rounded
/// corners, buttons, and rows of anti-aliased "text".
pub fn ui_like(width: u32, height: u32) -> TestImage {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    let background = [246, 247, 249];
    let sidebar = [32, 36, 48];
    let card = [255, 255, 255];
    let accent = [56, 112, 224];
    let text = [40, 44, 52];
    let header_height = height / 12;
    let sidebar_width = width / 6;
    for y in 0..height {
        for x in 0..width {
            let mut color = background;
            if y < header_height {
                let progress = x as f32 / width as f32;
                color = blend([30, 60, 140], [90, 50, 160], progress);
            } else if x < sidebar_width {
                color = sidebar;
                // Menu entries: light text stripes.
                let row = (y - header_height) % 40;
                if (12..22).contains(&row) && x > 16 && x < sidebar_width - 24 {
                    let glyph_column = (x / 7) % 3;
                    if glyph_column != 2 && hash(x / 7, y / 40, 7) % 4 != 0 {
                        color = blend(sidebar, [200, 205, 215], 0.85);
                    }
                }
            } else {
                // A grid of cards.
                let area_x = x - sidebar_width;
                let area_y = y - header_height;
                let card_width = (width - sidebar_width) / 3;
                let card_height = (height - header_height) / 3;
                let in_x = area_x % card_width;
                let in_y = area_y % card_height;
                let margin = 16;
                if in_x >= margin && in_x < card_width - margin && in_y >= margin && in_y < card_height - margin {
                    let (left, top) = (in_x - margin, in_y - margin);
                    let (inner_width, inner_height) = (card_width - 2 * margin, card_height - 2 * margin);
                    // Rounded corners, anti-aliased.
                    let radius = 12.0f32;
                    let corner_x = (left as f32).min((inner_width - 1 - left) as f32);
                    let corner_y = (top as f32).min((inner_height - 1 - top) as f32);
                    let mut coverage = 1.0;
                    if corner_x < radius && corner_y < radius {
                        let dx = radius - corner_x - 0.5;
                        let dy = radius - corner_y - 0.5;
                        coverage = (radius - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                    }
                    let mut inside = card;
                    // Text lines with anti-aliased glyph edges.
                    let line = top / 22;
                    let line_y = top % 22;
                    if line >= 1 && line <= 4 && (6..16).contains(&line_y) && left > 12 && left < inner_width - 40 {
                        let glyph = left / 8;
                        let glyph_x = left % 8;
                        if hash(glyph, line + area_y / card_height * 10, 3) % 5 != 0 {
                            let edge = match glyph_x {
                                0 | 7 => 0.0,
                                1 | 6 => 0.45,
                                _ => 1.0,
                            };
                            let stroke = if (line_y + glyph_x) % 3 == 0 { 0.6 } else { 1.0 };
                            inside = blend(card, text, edge * stroke);
                        }
                    }
                    // A button at the bottom of each card.
                    if top > inner_height - 44 && top < inner_height - 12 && left > 12 && left < 120 {
                        inside = accent;
                    }
                    color = blend(background, inside, coverage);
                }
            }
            data.extend_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    TestImage { width, height, data }
}

fn value_noise(x: f32, y: f32, salt: u32) -> f32 {
    let (cell_x, cell_y) = (x.floor(), y.floor());
    let (fraction_x, fraction_y) = (x - cell_x, y - cell_y);
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let corner = |dx: u32, dy: u32| (hash(cell_x as u32 + dx, cell_y as u32 + dy, salt) & 0xffff) as f32 / 65535.0;
    let top = corner(0, 0) + (corner(1, 0) - corner(0, 0)) * smooth(fraction_x);
    let bottom = corner(0, 1) + (corner(1, 1) - corner(0, 1)) * smooth(fraction_x);
    top + (bottom - top) * smooth(fraction_y)
}

/// Smooth colour fields with detail at several scales and a little grain:
/// thousands of distinct colours, like a photograph.
pub fn photo_like(width: u32, height: u32) -> TestImage {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            let mut channels = [0f32; 3];
            for (channel, value) in channels.iter_mut().enumerate() {
                let salt = channel as u32 * 101;
                let detail = value_noise(u * 6.0, v * 4.0, salt) * 0.55
                    + value_noise(u * 24.0, v * 16.0, salt + 1) * 0.3
                    + value_noise(u * 96.0, v * 64.0, salt + 2) * 0.15;
                let sky = [0.35 + 0.4 * v, 0.55 + 0.2 * v, 0.85 - 0.5 * v][channel];
                *value = sky * 0.5 + detail * 0.5;
            }
            let grain = (hash(x, y, 9) & 15) as f32 / 255.0 - 0.03;
            let to_byte = |value: f32| ((value + grain).clamp(0.0, 1.0) * 255.0).round() as u8;
            data.extend_from_slice(&[to_byte(channels[0]), to_byte(channels[1]), to_byte(channels[2]), 255]);
        }
    }
    TestImage { width, height, data }
}
