//! The Dartvel terminal runner: a Flutter application rendered off-screen
//! and streamed to a terminal (Kitty graphics, Sixel, coloured cells, or the
//! Linux framebuffer), with mouse and keyboard input going back.
//!
//! The engine renders with its software renderer into memory. The output
//! thread takes the newest frame, finds the tiles that changed, encodes only
//! those for the terminal, and adapts the frame rate to what the terminal
//! can take. The input thread turns terminal bytes into events the platform
//! thread hands to the engine.
#[cfg(unix)]
mod ffi_state;
#[cfg(unix)]
mod input_thread;
#[cfg(unix)]
mod keys;
#[cfg(unix)]
mod output;
#[cfg(unix)]
mod platform_messages;
#[cfg(unix)]
mod runner;
#[cfg(unix)]
mod startup;

mod error;

pub use error::*;
#[cfg(unix)]
pub use runner::run;
