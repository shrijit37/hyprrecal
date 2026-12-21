//! Screenshot capture value types shared by the core and the capture adapter.
//!
//! The command runner and PNG decoder live in `adapters::capture`; the core
//! only carries the captured frame across the `ScreenCapture` port.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct CaptureResult {
    pub timestamp: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub png_bytes: Vec<u8>,
    pub sha256: String,
    pub backend: String,
}

/// Focused window bounds in compositor coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRegion {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

impl CaptureRegion {
    /// `grim -g` accepts `"x,y wxh"`.
    pub fn grim_geometry(self) -> String {
        format!("{},{} {}x{}", self.x, self.y, self.width, self.height)
    }
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}
