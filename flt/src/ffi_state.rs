//! What the Dart side reads about the terminal: `DV.Platform.terminal`.
//!
//! Exported from the runner executable as C functions, which Dart finds with
//! `DynamicLibrary.process()` -- FFI, as Dartvel's native rule asks, not a
//! platform channel. `dartvel_terminal_state` copies the current state;
//! `dartvel_terminal_listen` registers a callback (a Dart
//! `NativeCallable.listener`) called with the new version number whenever
//! the size, the frame rate or the output changes.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

/// Mirrors `DvTerminalState` in dartvel_runtimes_pro's FFI bindings. Field
/// order and widths are the contract; append, never reorder.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DvTerminalState {
    pub columns: u32,
    pub rows: u32,
    /// 0 cells, 1 Kitty, 2 Sixel, 3 framebuffer.
    pub graphics: u32,
    /// 0 half-block, 1 sextant, 2 octant.
    pub cells: u32,
    /// 16, 256 or 16777216.
    pub colors: u32,
    /// Frames per second the runner is sending at now.
    pub frame_rate: u32,
    /// 0 none, 1 tmux, 2 screen.
    pub multiplexer: u32,
    /// Cell size in pixels (0 in cell modes when unknown).
    pub cell_width: u32,
    pub cell_height: u32,
}

static STATE: Mutex<DvTerminalState> = Mutex::new(DvTerminalState {
    columns: 0,
    rows: 0,
    graphics: 0,
    cells: 0,
    colors: 0,
    frame_rate: 0,
    multiplexer: 0,
    cell_width: 0,
    cell_height: 0,
});
static VERSION: AtomicU32 = AtomicU32::new(0);
static LISTENERS: Mutex<Vec<extern "C" fn(u32)>> = Mutex::new(Vec::new());

/// Applies `change` and, if anything changed, tells every listener.
pub fn update(change: impl FnOnce(&mut DvTerminalState)) {
    let changed = {
        let mut state = STATE.lock().unwrap();
        let before = *state;
        change(&mut state);
        *state != before
    };
    if changed {
        let version = VERSION.fetch_add(1, Ordering::SeqCst) + 1;
        for listener in LISTENERS.lock().unwrap().iter() {
            listener(version);
        }
    }
}

pub fn current() -> DvTerminalState {
    *STATE.lock().unwrap()
}

/// Copies the state into `out` and returns its version; 0 means the runner
/// has not published anything yet.
#[no_mangle]
pub extern "C" fn dartvel_terminal_state(out: *mut DvTerminalState) -> u32 {
    if !out.is_null() {
        // SAFETY: the caller passes a pointer to a DvTerminalState it owns.
        unsafe { *out = current() };
    }
    VERSION.load(Ordering::SeqCst)
}

/// Registers `callback` for state changes. Null is ignored.
#[no_mangle]
pub extern "C" fn dartvel_terminal_listen(callback: Option<extern "C" fn(u32)>) {
    if let Some(callback) = callback {
        LISTENERS.lock().unwrap().push(callback);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static HEARD: AtomicU32 = AtomicU32::new(0);
    extern "C" fn listener(version: u32) {
        HEARD.store(version, Ordering::SeqCst);
    }

    #[test]
    fn listeners_hear_changes_and_not_repeats() {
        dartvel_terminal_listen(Some(listener));
        update(|state| state.frame_rate = 60);
        let first = HEARD.load(Ordering::SeqCst);
        assert!(first > 0);
        update(|state| state.frame_rate = 60);
        assert_eq!(HEARD.load(Ordering::SeqCst), first, "no change, no call");
        update(|state| state.frame_rate = 30);
        assert_eq!(HEARD.load(Ordering::SeqCst), first + 1);
        let mut read = DvTerminalState::default();
        assert_eq!(dartvel_terminal_state(&mut read), first + 1);
        assert_eq!(read.frame_rate, 30);
    }

    #[test]
    fn the_layout_is_nine_u32s() {
        assert_eq!(std::mem::size_of::<DvTerminalState>(), 36);
    }
}
