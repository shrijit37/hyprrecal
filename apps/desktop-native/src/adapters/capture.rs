//! Screenshot capture adapter: runs the configured command, decodes the PNG,
//! and reports the capture to the core through the `ScreenCapture` port.
//!
//! Default backend shells out to `grim` on Wayland (Hyprland friendly, no X11
//! dependency). External tools are invoked with a bounded timeout and stdout
//! is capped to avoid memory spikes.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use png::Decoder;
use std::{
    io::Cursor,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{process::Command, time::timeout};

use crate::daemon::capture::{CaptureRegion, CaptureResult, hex_encode};
use crate::daemon::config::Config;
use crate::daemon::ports::{Clock, ImageEncoder, ScreenCapture};

/// PNG encoder used for changed-region crops.
pub struct PngEncoder;

impl ImageEncoder for PngEncoder {
    fn encode_png(&self, rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
        use png::{ColorType, Encoder};
        let mut buf = Vec::with_capacity(rgba.len() / 2);
        {
            let mut encoder = Encoder::new(&mut buf, width, height);
            encoder.set_color(ColorType::Rgba);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(rgba)?;
        }
        Ok(buf)
    }
}

#[derive(Clone)]
struct Settings {
    command: String,
    timeout: Duration,
}

/// Command-backed screen capture adapter. Config reloads replace the command
/// and timeout without restarting the daemon.
pub struct CommandCapture {
    settings: Mutex<Settings>,
    clock: Arc<dyn Clock>,
}

impl CommandCapture {
    pub fn new(cfg: &Config, clock: Arc<dyn Clock>) -> Self {
        Self {
            settings: Mutex::new(settings_from_config(cfg)),
            clock,
        }
    }
}

fn settings_from_config(cfg: &Config) -> Settings {
    Settings {
        command: cfg.capture.screenshot_command.clone(),
        timeout: Duration::from_millis(cfg.capture.timeout_ms.max(100)),
    }
}

#[async_trait]
impl ScreenCapture for CommandCapture {
    async fn capture(&self, region: Option<CaptureRegion>) -> Result<CaptureResult> {
        let settings = self
            .settings
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let timestamp = self.clock.now_iso();
        let (program, args) = build_capture_command(&settings.command, region)?;
        let result = timeout(settings.timeout, async {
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

    fn reload_config(&self, cfg: &Config) -> Result<()> {
        *self
            .settings
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = settings_from_config(cfg);
        Ok(())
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

/// Decode one screenshot PNG into RGBA pixels and its content hash.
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
fn shell_words(s: &str) -> Vec<String> {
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
