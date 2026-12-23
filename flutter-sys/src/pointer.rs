use crate::sys;

pub enum FlutterPointerPhase {
    Add,
    Remove,
    Hover,
    Down,
    Move,
    Up,
}

impl From<FlutterPointerPhase> for sys::FlutterPointerPhase {
    fn from(value: FlutterPointerPhase) -> Self {
        match value {
            FlutterPointerPhase::Add => sys::FlutterPointerPhase_kAdd,
            FlutterPointerPhase::Remove => sys::FlutterPointerPhase_kRemove,
            FlutterPointerPhase::Hover => sys::FlutterPointerPhase_kHover,
            FlutterPointerPhase::Down => sys::FlutterPointerPhase_kDown,
            FlutterPointerPhase::Move => sys::FlutterPointerPhase_kMove,
            FlutterPointerPhase::Up => sys::FlutterPointerPhase_kUp,
        }
    }
}

pub enum FlutterPointerSignalKind {
    None,
    Scroll,
}

impl From<FlutterPointerSignalKind> for sys::FlutterPointerSignalKind {
    fn from(value: FlutterPointerSignalKind) -> Self {
        match value {
            FlutterPointerSignalKind::None => sys::FlutterPointerSignalKind_kFlutterPointerSignalKindNone,
            FlutterPointerSignalKind::Scroll => sys::FlutterPointerSignalKind_kFlutterPointerSignalKindScroll,
        }
    }
}

/// Flutter's mouse button bits.
pub mod buttons {
    pub const PRIMARY: i64 = 1;
    pub const SECONDARY: i64 = 2;
    pub const MIDDLE: i64 = 4;
    pub const BACK: i64 = 8;
    pub const FORWARD: i64 = 16;
}
