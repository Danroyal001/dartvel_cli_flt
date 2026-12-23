//! The whole output path the runner drives, without an engine: decide the
//! output from the terminal's answers, size the frame, find what changed,
//! and encode only that.

use flt_term::damage::DamageTracker;
use flt_term::detect::{decide, Environment, Output, Replies};
use flt_term::encoder::for_decision;
use flt_term::frame::{CellShape, ColorDepth, Frame, PixelFormat};
use flt_term::geometry::{geometry, TerminalSize};

const SIZE: TerminalSize = TerminalSize { columns: 4, rows: 2, width_pixels: 0, height_pixels: 0 };

fn environment(term: &str, colorterm: &str) -> Environment {
    Environment { term: term.into(), colorterm: colorterm.into(), ..Environment::default() }
}

/// RGBA pixels, every one `background` except those `paint` colours.
fn frame_pixels(width: u32, height: u32, paint: impl Fn(u32, u32) -> Option<[u8; 3]>) -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let [red, green, blue] = paint(x, y).unwrap_or([255, 255, 255]);
            data.extend_from_slice(&[red, green, blue, 255]);
        }
    }
    data
}

#[test]
fn a_plain_terminal_gets_half_blocks_and_only_changed_cells_are_redrawn() {
    let decision = decide(&environment("xterm-256color", "truecolor"), &Replies::default());
    assert_eq!(decision.output, Output::Cells);
    assert_eq!(decision.cells, CellShape::HalfBlock);
    assert_eq!(decision.color, ColorDepth::TrueColor);

    let layout = geometry(&decision, SIZE, None, None);
    assert_eq!((layout.frame_width, layout.frame_height), (4, 4));
    let mut encoder = for_decision(&decision).expect("cells have an encoder");
    let mut damage = DamageTracker::new();

    let white = frame_pixels(4, 4, |_, _| None);
    let frame = Frame::packed(4, 4, PixelFormat::Rgba8, &white);
    let regions = damage.diff(&frame, layout.cells.cell_width, layout.cells.cell_height);
    let mut out = Vec::new();
    encoder.encode(&frame, &regions, &layout.cells, &mut out);
    let first = String::from_utf8(out).unwrap();
    assert!(first.starts_with("\x1b[1;1H\x1b[48;2;255;255;255m"), "{first:?}");
    assert_eq!(first.matches(' ').count(), 8, "every cell drawn once: {first:?}");

    // One red sub-cell at the top of the third column of the second row.
    let dotted = frame_pixels(4, 4, |x, y| (x == 2 && y == 2).then_some([255, 0, 0]));
    let frame = Frame::packed(4, 4, PixelFormat::Rgba8, &dotted);
    let regions = damage.diff(&frame, layout.cells.cell_width, layout.cells.cell_height);
    let mut out = Vec::new();
    encoder.encode(&frame, &regions, &layout.cells, &mut out);
    assert_eq!(String::from_utf8(out).unwrap(), "\x1b[2;3H\x1b[38;2;255;0;0;48;2;255;255;255m▀\x1b[0m");

    // The same frame again: nothing to send.
    let regions = damage.diff(&frame, layout.cells.cell_width, layout.cells.cell_height);
    let mut out = Vec::new();
    encoder.encode(&frame, &regions, &layout.cells, &mut out);
    assert!(out.is_empty());
}

#[test]
fn a_sixel_terminal_gets_sixel_images() {
    let mut replies = Replies::default();
    replies.device_attributes = Some(vec![62, 4, 22]);
    let decision = decide(&environment("xterm", ""), &replies);
    assert_eq!(decision.output, Output::Sixel);
    let layout = geometry(&decision, SIZE, None, None);
    let mut encoder = for_decision(&decision).expect("sixel has an encoder");
    let pixels = frame_pixels(layout.frame_width, layout.frame_height, |_, _| None);
    let frame = Frame::packed(layout.frame_width, layout.frame_height, PixelFormat::Rgba8, &pixels);
    let mut out = Vec::new();
    encoder.encode(&frame, &[frame.bounds()], &layout.cells, &mut out);
    let bytes = String::from_utf8(out).unwrap();
    assert!(bytes.starts_with("\x1b[1;1H\x1bP0;1;0q"), "{bytes:?}");
    assert!(bytes.ends_with("\x1b\\"));
}

#[test]
fn a_kitty_terminal_gets_kitty_graphics() {
    let mut replies = Replies::default();
    replies.kitty_graphics = Some(true);
    let decision = decide(&environment("xterm-kitty", "truecolor"), &replies);
    assert_eq!(decision.output, Output::Kitty { placeholders: false });
    let layout = geometry(&decision, SIZE, None, None);
    let mut encoder = for_decision(&decision).expect("kitty has an encoder");
    let pixels = frame_pixels(layout.frame_width, layout.frame_height, |_, _| None);
    let frame = Frame::packed(layout.frame_width, layout.frame_height, PixelFormat::Rgba8, &pixels);
    let mut out = Vec::new();
    encoder.encode(&frame, &[frame.bounds()], &layout.cells, &mut out);
    assert!(String::from_utf8_lossy(&out).contains("\x1b_G"));
}

#[test]
fn the_framebuffer_is_drawn_by_the_runner_not_an_escape_encoder() {
    let mut environment = environment("linux", "");
    environment.linux_console = true;
    environment.framebuffer_writable = true;
    let decision = decide(&environment, &Replies::default());
    assert_eq!(decision.output, Output::Framebuffer);
    assert!(for_decision(&decision).is_none());
}
