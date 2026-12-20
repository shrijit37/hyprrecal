//! Pixel diff + connected component labeling for cropped change regions.
//!
//! Grayscale image rows are compared pixel-wise (XOR or absolute difference).
//! A binary mask is thresholded, then 8-connected component labeling finds
//! changed regions. Regions are merged when overlapping after padding, capped
//! by config, and returned as crop rectangles.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use crate::daemon::config::DiffConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffAlgorithm {
    Xor,
    AbsDiff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn area(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    fn intersects(&self, other: &Rect) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }

    fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Rect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffStats {
    pub algorithm: DiffAlgorithm,
    pub width: u32,
    pub height: u32,
    pub threshold: u8,
    pub changed_pixels: usize,
    pub changed_ratio: f32,
    pub components: usize,
    pub is_idle: bool,
    pub regions: Vec<Rect>,
    pub computed_at: String,
}

#[derive(Debug, Clone)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl GrayImage {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        let expected = width as usize * height as usize;
        if pixels.len() != expected {
            bail!(
                "gray image pixel count {} != {}x{}",
                pixels.len(),
                width,
                height
            );
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

/// Stats for an unchanged frame. Lets the capture loop skip gray conversion
/// and pixel diffing when the screenshot bytes match the previous frame.
pub fn no_change_stats(
    width: u32,
    height: u32,
    cfg: &DiffConfig,
    computed_at: String,
) -> Result<DiffStats> {
    if width == 0 || height == 0 {
        bail!("frame dimensions must be non-zero");
    }
    let algorithm = match cfg.algorithm.as_str() {
        "xor" => DiffAlgorithm::Xor,
        "absdiff" => DiffAlgorithm::AbsDiff,
        other => bail!("unknown diff algorithm '{other}'"),
    };
    Ok(DiffStats {
        algorithm,
        width,
        height,
        threshold: cfg.pixel_threshold,
        changed_pixels: 0,
        changed_ratio: 0.0,
        components: 0,
        is_idle: true,
        regions: Vec::new(),
        computed_at,
    })
}

/// Compute diff and CCL regions from two grayscale frames.
pub fn compute(
    prev: &GrayImage,
    curr: &GrayImage,
    cfg: &DiffConfig,
    max_regions: usize,
    computed_at: String,
) -> Result<DiffStats> {
    if prev.width != curr.width || prev.height != curr.height {
        bail!(
            "frame size mismatch: {}x{} vs {}x{}",
            prev.width,
            prev.height,
            curr.width,
            curr.height
        );
    }
    let algorithm = match cfg.algorithm.as_str() {
        "xor" => DiffAlgorithm::Xor,
        "absdiff" => DiffAlgorithm::AbsDiff,
        other => bail!("unknown diff algorithm '{other}'"),
    };
    if curr.width == 0 || curr.height == 0 || prev.width == 0 || prev.height == 0 {
        bail!("frame dimensions must be non-zero");
    }
    let w = curr.width as usize;
    let h = curr.height as usize;
    let mut mask = vec![false; w * h];
    let mut changed = 0usize;
    for i in 0..w * h {
        let a = prev.pixels[i];
        let b = curr.pixels[i];
        let delta = match algorithm {
            DiffAlgorithm::Xor => a ^ b,
            DiffAlgorithm::AbsDiff => a.abs_diff(b),
        };
        if delta > cfg.pixel_threshold {
            mask[i] = true;
            changed += 1;
        }
    }
    let changed_ratio = changed as f32 / (w * h) as f32;
    // A frame is idle when either the ratio is below the threshold or every
    // changed component is below min_component_pixels (noise/cursor jitter).
    let components_for_idle = label_components(&mask, w, h, cfg.min_component_pixels);
    let is_idle = changed_ratio <= cfg.idle_changed_ratio || components_for_idle.is_empty();

    let components = components_for_idle;
    let padding = cfg.region_padding;
    let mut regions: Vec<Rect> = components
        .into_iter()
        .map(|c| {
            let x = c.min_x.saturating_sub(padding);
            let y = c.min_y.saturating_sub(padding);
            let right = (c.max_x + 1 + padding).min(curr.width - 1);
            let bottom = (c.max_y + 1 + padding).min(curr.height - 1);
            Rect {
                x,
                y,
                width: right - x + 1,
                height: bottom - y + 1,
            }
        })
        .collect();
    regions.sort_by_key(|r| (r.y, r.x));
    let merged = merge_overlapping(regions);
    let regions = if merged.len() > max_regions {
        // Keep the largest regions; deterministic ordering by area then position.
        let mut scored: Vec<_> = merged.into_iter().enumerate().collect();
        scored.sort_by(|(ia, a), (ib, b)| {
            b.area()
                .cmp(&a.area())
                .then_with(|| a.y.cmp(&b.y).then_with(|| a.x.cmp(&b.x)))
                .then_with(|| ia.cmp(ib))
        });
        let mut kept: Vec<Rect> = scored
            .into_iter()
            .take(max_regions)
            .map(|(_, r)| r)
            .collect();
        kept.sort_by_key(|r| (r.y, r.x));
        kept
    } else {
        merged
    };

    Ok(DiffStats {
        algorithm,
        width: curr.width,
        height: curr.height,
        threshold: cfg.pixel_threshold,
        changed_pixels: changed,
        changed_ratio,
        components: if is_idle { 0 } else { regions.len() },
        is_idle,
        regions,
        computed_at,
    })
}

#[derive(Clone, Copy)]
struct Component {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    pixels: usize,
}

/// 8-connected component labeling using a BFS flood fill.
fn label_components(mask: &[bool], w: usize, h: usize, min_pixels: usize) -> Vec<Component> {
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if !mask[idx] || seen[idx] {
                continue;
            }
            let mut queue = VecDeque::with_capacity(32);
            queue.push_back((x, y));
            seen[idx] = true;
            let mut comp = Component {
                min_x: x as u32,
                min_y: y as u32,
                max_x: x as u32,
                max_y: y as u32,
                pixels: 0,
            };
            while let Some((cx, cy)) = queue.pop_front() {
                comp.pixels += 1;
                comp.min_x = comp.min_x.min(cx as u32);
                comp.min_y = comp.min_y.min(cy as u32);
                comp.max_x = comp.max_x.max(cx as u32);
                comp.max_y = comp.max_y.max(cy as u32);
                for ny in cy.saturating_sub(1)..=(cy + 1).min(h - 1) {
                    for nx in cx.saturating_sub(1)..=(cx + 1).min(w - 1) {
                        let ni = ny * w + nx;
                        if mask[ni] && !seen[ni] {
                            seen[ni] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
            if comp.pixels >= min_pixels {
                out.push(comp);
            }
        }
    }
    out
}

fn merge_overlapping(mut rects: Vec<Rect>) -> Vec<Rect> {
    let mut merged: Vec<Rect> = Vec::with_capacity(rects.len());
    rects.sort_by_key(|r| (r.y, r.x));
    for rect in rects {
        let mut combined = rect;
        loop {
            let mut found = None;
            for (i, existing) in merged.iter().enumerate() {
                if existing.intersects(&combined) {
                    found = Some((i, existing.union(&combined)));
                    break;
                }
            }
            match found {
                Some((i, union)) => {
                    combined = union;
                    merged.remove(i);
                }
                None => break,
            }
        }
        merged.push(combined);
    }
    merged.sort_by_key(|r| (r.y, r.x));
    merged
}

/// Extract crop bytes from an RGBA image using diff regions.
pub fn crop_rgba(rgba: &[u8], width: u32, height: u32, rect: &Rect) -> Result<Vec<u8>> {
    if rect.x + rect.width > width || rect.y + rect.height > height {
        bail!("crop rect outside image bounds");
    }
    let mut out = Vec::with_capacity(rect.width as usize * rect.height as usize * 4);
    for y in rect.y..rect.y + rect.height {
        let start = (y as usize * width as usize + rect.x as usize) * 4;
        let end = start + rect.width as usize * 4;
        out.extend_from_slice(&rgba[start..end]);
    }
    Ok(out)
}

/// Convert RGBA bytes to a luma plane with integer coefficients (fast, no float).
pub fn rgba_to_gray(rgba: &[u8]) -> Result<Vec<u8>> {
    if !rgba.len().is_multiple_of(4) {
        bail!("rgba byte length must be divisible by 4");
    }
    let mut out = Vec::with_capacity(rgba.len() / 4);
    for px in rgba.as_chunks::<4>().0 {
        let luma = (px[0] as u32 * 77 + px[1] as u32 * 150 + px[2] as u32 * 29) >> 8;
        out.push(luma as u8);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::config::DiffConfig;

    fn img(w: u32, h: u32, v: u8) -> GrayImage {
        GrayImage::new(w, h, vec![v; w as usize * h as usize]).unwrap()
    }

    fn fixed_iso() -> String {
        "2026-01-02T12:00:00.000Z".to_string()
    }

    #[test]
    fn no_diff_is_idle() {
        let cfg = DiffConfig::default();
        let a = img(10, 10, 100);
        let stats = compute(&a, &a, &cfg, 16, fixed_iso()).unwrap();
        assert!(stats.is_idle);
        assert_eq!(stats.changed_pixels, 0);
        assert!(stats.regions.is_empty());
    }

    #[test]
    fn single_region_detected() {
        let cfg = DiffConfig {
            min_component_pixels: 1,
            region_padding: 0,
            ..Default::default()
        };
        let mut a = img(10, 10, 0);
        a.pixels[5 * 10 + 5] = 255;
        let b = img(10, 10, 0);
        let stats = compute(&b, &a, &cfg, 16, fixed_iso()).unwrap();
        assert!(!stats.is_idle);
        assert_eq!(stats.regions.len(), 1);
        assert_eq!(stats.regions[0].x, 5);
        assert_eq!(stats.regions[0].y, 5);
    }

    #[test]
    fn xor_and_absdiff_both_detect_change() {
        for algo in ["xor", "absdiff"] {
            let cfg = DiffConfig {
                algorithm: algo.to_string(),
                min_component_pixels: 1,
                region_padding: 0,
                ..Default::default()
            };
            let mut a = img(4, 4, 0);
            a.pixels[1] = 255;
            let b = img(4, 4, 0);
            assert!(!compute(&b, &a, &cfg, 16, fixed_iso()).unwrap().is_idle);
        }
    }

    #[test]
    fn min_component_filters_noise() {
        let cfg = DiffConfig {
            min_component_pixels: 10,
            region_padding: 0,
            ..Default::default()
        };
        let mut a = img(20, 20, 0);
        a.pixels[0] = 255;
        let b = img(20, 20, 0);
        let stats = compute(&b, &a, &cfg, 16, fixed_iso()).unwrap();
        assert!(stats.regions.is_empty());
        assert!(stats.is_idle);
    }

    #[test]
    fn max_regions_capped_deterministically() {
        let cfg = DiffConfig {
            min_component_pixels: 1,
            region_padding: 0,
            ..Default::default()
        };
        let mut a = img(20, 20, 0);
        for x in [1usize, 10, 18] {
            a.pixels[x] = 255;
            a.pixels[10 * 20 + x] = 255;
        }
        let b = img(20, 20, 0);
        let stats = compute(&b, &a, &cfg, 2, fixed_iso()).unwrap();
        assert!(stats.regions.len() <= 2);
    }

    #[test]
    fn zero_dimension_frames_are_rejected() {
        let cfg = DiffConfig::default();
        let zero_width_a = GrayImage::new(0, 4, vec![]).unwrap();
        let zero_width_b = GrayImage::new(0, 4, vec![]).unwrap();
        assert!(compute(&zero_width_a, &zero_width_b, &cfg, 16, fixed_iso()).is_err());
        let zero_height_a = GrayImage::new(4, 0, vec![]).unwrap();
        let zero_height_b = GrayImage::new(4, 0, vec![]).unwrap();
        assert!(compute(&zero_height_a, &zero_height_b, &cfg, 16, fixed_iso()).is_err());

        // A zero-area previous frame must not reach `prev.pixels[i]`.
        let empty_prev = GrayImage::new(0, 0, vec![]).unwrap();
        let one_pixel = GrayImage::new(1, 1, vec![0]).unwrap();
        assert!(compute(&empty_prev, &one_pixel, &cfg, 16, fixed_iso()).is_err());
    }

    #[test]
    fn crop_extracts_correct_pixels() {
        let w = 4u32;
        let rgba: Vec<u8> = (0..(w * 4 * 4)).map(|i| (i % 251) as u8).collect();
        let crop = crop_rgba(
            &rgba,
            w,
            4,
            &Rect {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            },
        )
        .unwrap();
        assert_eq!(crop.len(), 16);
        let expected_start = ((w as usize) + 1) * 4;
        assert_eq!(crop[0..4], rgba[expected_start..expected_start + 4]);
    }
}
