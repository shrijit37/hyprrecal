//! Screenshot backend abstraction.
//!
//! Default backend shells out to `grim` on Wayland (Hyprland friendly, no X11
//! dependency). PNG decoding uses a small pure-Rust decoder. External tools are
//! invoked with a bounded timeout and stdout is capped to avoid memory spikes.

use anyhow::{Context, Result, bail};
use png::Decoder;
use serde::Serialize;
use std::{io::Cursor, process::Stdio, sync::Arc, time::Duration};
use tokio::{process::Command, time::timeout};

use crate::daemon::config::Config;
use crate::daemon::ports::Clock;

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

pub struct Screenshotter {
    command: String,
    timeout: Duration,
    clock: Arc<dyn Clock>,
}

impl Screenshotter {
    pub fn new(cfg: &Config, clock: Arc<dyn Clock>) -> Self {
        Self {
            command: cfg.capture.screenshot_command.clone(),
            timeout: Duration::from_millis(cfg.capture.timeout_ms.max(100)),
            clock,
        }
    }

    /// Run the configured screenshot command. When `region` is present and
    /// the command is `grim`, add `-g` so only the focused window is grabbed.
    pub async fn capture(&self, region: Option<CaptureRegion>) -> Result<CaptureResult> {
        let timestamp = self.clock.now_iso();
        let (program, args) = build_capture_command(&self.command, region)?;
        let result = timeout(self.timeout, async {
            Command::new(&program)
                .args(&args)
                .stdin(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .await
        })
        .await
        .with_context(|| format!("screenshot command '{program}' timed out"))??;

        if !result.status.success() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            bail!(
                "screenshot command '{program}' failed ({}): {}",
                result.status,
                stderr.trim()
            );
        }
        if result.stdout.len() > 128 * 1024 * 1024 {
            bail!("screenshot too large ({} bytes)", result.stdout.len());
        }
        decode_png(&result.stdout, &program, timestamp)
    }
}

/// Split the configured command and, for grim, add the focused region flag.
/// Other screenshot backends keep their own command untouched ("when supported").
fn build_capture_command(
    command: &str,
    region: Option<CaptureRegion>,
) -> Result<(String, Vec<String>)> {
    let mut parts = shell_words(command);
    if parts.is_empty() {
        bail!("empty screenshot_command");
    }
    let program = parts.remove(0);
    if let Some(region) = region {
        let basename = std::path::Path::new(&program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&program);
        if basename == "grim" && !parts.iter().any(|arg| arg == "-g") {
            parts.insert(0, region.grim_geometry());
            parts.insert(0, "-g".to_string());
        }
    }
    Ok((program, parts))
}

pub fn decode_png(bytes: &[u8], backend: &str, timestamp: String) -> Result<CaptureResult> {
    use sha2::{Digest, Sha256};
    let decoder = Decoder::new(Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .with_context(|| "decoding screenshot PNG header")?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| anyhow::anyhow!("PNG dimensions exceed address space"))?;
    let mut buf = vec![0; size];
    let info = reader
        .next_frame(&mut buf)
        .with_context(|| "decoding screenshot PNG frame")?;
    let width = info.width;
    let height = info.height;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => rgb_to_rgba(&buf),
        png::ColorType::Grayscale => gray_to_rgba(&buf),
        other => bail!("unsupported PNG color type {other:?}; expected RGB/RGBA/grayscale"),
    };
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let hash = hex_encode(hasher.finalize().as_slice());
    Ok(CaptureResult {
        timestamp,
        width,
        height,
        rgba,
        png_bytes: bytes.to_vec(),
        sha256: hash,
        backend: backend.to_string(),
    })
}

/// Minimal shell-like splitter: supports quotes, no escaping hell.
pub fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            Some(_) | None => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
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

fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for px in rgb.as_chunks::<3>().0 {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    out
}

fn gray_to_rgba(gray: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(gray.len() * 4);
    for &g in gray {
        out.extend_from_slice(&[g, g, g, 255]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_command() {
        assert_eq!(
            shell_words("grim -t png -o 'DP-1' -"),
            vec!["grim", "-t", "png", "-o", "DP-1", "-"]
        );
    }

    #[test]
    fn focused_region_adds_grim_geometry() {
        let region = CaptureRegion {
            x: 10,
            y: -20,
            width: 800,
            height: 600,
        };
        let (program, args) = build_capture_command("grim -t png -", Some(region)).unwrap();
        assert_eq!(program, "grim");
        assert_eq!(args, vec!["-g", "10,-20 800x600", "-t", "png", "-"]);

        // Existing explicit geometry wins; other backends are left untouched.
        let (_, custom) = build_capture_command("grim -g '1,1 2x2' -", Some(region)).unwrap();
        assert_eq!(custom, vec!["-g", "1,1 2x2", "-"]);
        let (_, other) = build_capture_command("wayshot -o -", Some(region)).unwrap();
        assert_eq!(other, vec!["-o", "-"]);
    }
}
