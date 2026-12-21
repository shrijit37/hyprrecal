//! Local OCR adapter: PP-OCR detection + recognition ONNX models run through
//! direct `ort` sessions (fastembed is text-embeddings only). Models and the
//! ONNX Runtime dylib come from the model store; the adapter never touches
//! the network.
//!
//! Pipeline per crop PNG: decode, detection probability map (DBNet), box
//! extraction (`ocr_post`), per-box crop and resize, recognition (CRNN +
//! CTC), then joined text with the mean character confidence. Inference runs
//! inside `spawn_blocking` on the shared process-wide ONNX Runtime
//! environment.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use ndarray::Array2;
use ort::session::Session;
use ort::value::Tensor;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::warn;

use crate::adapters::local_embeddings::{ConfigSection, LocalModelReadiness};
use crate::adapters::ocr_post::{
    TextBox, boxes_from_probmap, crop_rgba_box, ctc_decode, rgba_to_chw_normalized,
};
use crate::daemon::models::ModelKind;
use crate::daemon::ports::{OcrClient, OcrResponse};

/// Detection settings (PP-OCR defaults).
const DET_THRESHOLD: f32 = 0.3;
const DET_UNCLIP_RATIO: f32 = 1.5;
const DET_MIN_SIZE_PX: u32 = 3;
const DET_MAX_DIM: u32 = 960;
/// Recognition input height for mobile rec models; width fits the box aspect
/// and pads to the model's dynamic width.
const REC_HEIGHT: u32 = 48;

/// Both loaded ONNX sessions plus the character dictionary.
struct OcrSessions {
    det: Session,
    rec: Session,
    dict: Vec<String>,
}

/// Loaded sessions plus the config key they were built for. A reload that
/// changes the model id or the thread count makes the next call rebuild.
struct LoadedOcr {
    key: (String, usize),
    sessions: Arc<OcrSessions>,
}

/// Readiness + lazy loading. Cheap to clone; sessions load on first use and
/// rebuild when the config key changes.
pub struct LocalOcrClient {
    readiness: LocalModelReadiness,
    /// Taken out of the slot for each inference call (sessions need `&mut`);
    /// put back when the call finishes.
    sessions: Mutex<Option<LoadedOcr>>,
}

impl LocalOcrClient {
    pub fn new(readiness: LocalModelReadiness) -> Self {
        Self {
            readiness,
            sessions: Mutex::new(None),
        }
    }

    /// The config key the current settings imply.
    fn session_key(&self) -> (String, usize) {
        self.readiness.session_key()
    }

    async fn load_sessions(&self, model_id: String, threads: usize) -> Result<Arc<OcrSessions>> {
        let readiness = self.readiness.clone();
        tokio::task::spawn_blocking(move || build_sessions(&readiness, &model_id, threads))
            .await
            .context("OCR model load task panicked")?
    }
}

/// Build both sessions from installed files. No network access.
fn build_sessions(
    readiness: &LocalModelReadiness,
    model_id: &str,
    threads: usize,
) -> Result<Arc<OcrSessions>> {
    if !matches!(
        crate::daemon::models::entry(model_id),
        Some(entry) if entry.kind == ModelKind::Ocr
    ) {
        bail!("configured OCR model '{model_id}' is not in the catalog");
    }
    let dir = crate::adapters::model_store::model_dir(readiness.data_dir(), model_id);
    let read = |name: &str| -> Result<Vec<u8>> {
        std::fs::read(dir.join(name))
            .with_context(|| format!("reading {name} from {}", dir.display()))
    };
    let det_bytes = read("det.onnx")?;
    let rec_bytes = read("rec.onnx")?;
    let dict_raw = read("dict.txt")?;
    let dict: Vec<String> = String::from_utf8_lossy(&dict_raw)
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if dict.is_empty() {
        bail!("OCR dictionary is empty");
    }

    let environment = crate::adapters::local_embeddings::ort_environment(readiness.data_dir())?;
    let threads = threads.max(1);
    let det = Session::builder(&environment)
        .context("building det session builder")?
        .with_intra_threads(threads)
        .map_err(|e| anyhow::anyhow!("setting det intra-op threads: {e}"))?
        .commit_from_memory(&det_bytes)
        .map_err(|e| anyhow::anyhow!("loading OCR det model: {e}"))?;
    let rec = Session::builder(&environment)
        .context("building rec session builder")?
        .with_intra_threads(threads)
        .map_err(|e| anyhow::anyhow!("setting rec intra-op threads: {e}"))?
        .commit_from_memory(&rec_bytes)
        .map_err(|e| anyhow::anyhow!("loading OCR rec model: {e}"))?;
    Ok(Arc::new(OcrSessions { det, rec, dict }))
}

/// Decode a PNG crop to RGBA pixels using the shared capture decoder.
fn decode_crop(png: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let capture = crate::daemon::capture::decode_png(png, "local-ocr", String::new())
        .context("decoding crop PNG")?;
    Ok((capture.rgba, capture.width, capture.height))
}

/// Run the detection model and return the `[H, W]` probability map plus the
/// resized input dimensions (needed to map boxes back to source pixels).
/// DBNet down-samples three times, so input sides must be multiples of 32.
fn run_det(
    det: &mut Session,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(Array2<f32>, u32, u32)> {
    let (resized_w, resized_h, resized) =
        resize_rgba_div32(rgba, width, height, DET_MAX_DIM, DET_MAX_DIM);
    let chw = rgba_to_chw_normalized(&resized, resized_w as usize, resized_h as usize);
    let tensor = Tensor::from_array((vec![1i64, 3, resized_h as i64, resized_w as i64], chw))
        .context("building det input tensor")?;
    let outputs = det
        .run(ort::inputs!["x" => tensor])
        .map_err(|e| anyhow::anyhow!("det inference failed: {e}"))?;
    let map = extract_probmap(outputs)?;
    Ok((map, resized_w, resized_h))
}

/// Pull the `[H, W]` sigmoid map out of the det model output (shape
/// `[1,1,H,W]` in practice; lower ranks tolerated).
fn extract_probmap(outputs: ort::session::SessionOutputs<'_>) -> Result<Array2<f32>> {
    let (_, value) = outputs
        .into_iter()
        .next()
        .context("det model returned no outputs")?;
    let view = value
        .try_extract_array::<f32>()
        .map_err(|e| anyhow::anyhow!("det output extract failed: {e}"))?;
    let dims: Vec<usize> = view.shape().to_vec();
    let (h, w) = match dims.len() {
        4 => (dims[2], dims[3]),
        3 => (dims[1], dims[2]),
        2 => (dims[0], dims[1]),
        other => bail!("unexpected det output rank {other}: {dims:?}"),
    };
    // The blob may hold exactly [H, W] at the tail; the [1,1] prefix (if any)
    // is the same map.
    let flat = view.iter().copied().collect::<Vec<f32>>();
    if flat.len() < h * w {
        bail!("det output too small: {} < {h}x{w}", flat.len());
    }
    let offset = flat.len() - h * w;
    Array2::from_shape_vec((h, w), flat[offset..].to_vec()).context("reshaping det output")
}

/// Target width and fixed height for the recognition model. The width follows
/// the box aspect at `REC_HEIGHT`; it is not capped, so short wide boxes keep
/// the model's required height instead of being shrunk by a width limit.
fn rec_input_size(width: u32, height: u32) -> (u32, u32) {
    let scale = REC_HEIGHT as f32 / height.max(1) as f32;
    let fitted_w = ((width.max(1) as f32 * scale).ceil() as u32).max(1);
    (fitted_w, REC_HEIGHT)
}

/// Run the recognition model over one resized box and CTC-decode it.
fn run_rec(
    rec: &mut Session,
    dict: &[String],
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(String, f32)> {
    // Fit height 48 keeping aspect; the model accepts dynamic width.
    let (fitted_w, target_h) = rec_input_size(width, height);
    let (resized_w, resized_h, resized) = resize_rgba(rgba, width, height, fitted_w, target_h);
    let chw = rgba_to_chw_normalized(&resized, resized_w as usize, resized_h as usize);
    let tensor = Tensor::from_array((vec![1i64, 3, resized_h as i64, resized_w as i64], chw))
        .context("building rec input tensor")?;
    let outputs = rec
        .run(ort::inputs!["x" => tensor])
        .map_err(|e| anyhow::anyhow!("rec inference failed: {e}"))?;
    let (_, value) = outputs
        .into_iter()
        .next()
        .context("rec model returned no outputs")?;
    let view = value
        .try_extract_array::<f32>()
        .map_err(|e| anyhow::anyhow!("rec output extract failed: {e}"))?;
    let dims: Vec<usize> = view.shape().to_vec();
    let (seq, classes) = match dims.len() {
        3 => (dims[1], dims[2]),
        2 => (dims[0], dims[1]),
        other => bail!("unexpected rec output rank {other}: {dims:?}"),
    };
    if classes != dict.len() + 2 {
        bail!(
            "rec output has {classes} classes but the dictionary expects {}",
            dict.len() + 2
        );
    }
    let flat = view.iter().copied().collect::<Vec<f32>>();
    if flat.len() < seq * classes {
        bail!("rec output too small: {} < {seq}x{classes}", flat.len());
    }
    let offset = flat.len() - seq * classes;
    let frames: Vec<Vec<f32>> = (0..seq)
        .map(|t| flat[offset + t * classes..offset + (t + 1) * classes].to_vec())
        .collect();
    Ok(ctc_decode(&frames, dict))
}

/// Nearest-neighbor resize of an RGBA buffer to fit inside max dims (keeps
/// aspect). It scales up when the source is smaller than max dims, so a short
/// crop still fills the recognition model's fixed 48-row input.
fn resize_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    let scale_w = max_w as f32 / width.max(1) as f32;
    let scale_h = max_h as f32 / height.max(1) as f32;
    let scale = scale_w.min(scale_h);
    let new_w = ((width as f32 * scale).round() as u32).clamp(1, max_w.max(1));
    let new_h = ((height as f32 * scale).round() as u32).clamp(1, max_h.max(1));
    if new_w == width && new_h == height {
        return (new_w, new_h, rgba.to_vec());
    }
    let mut out = vec![0u8; (new_w * new_h * 4) as usize];
    for y in 0..new_h {
        let sy = ((y as f32 / scale) as usize).min(height as usize - 1) * width as usize;
        for x in 0..new_w {
            let sx = ((x as f32 / scale) as usize).min(width as usize - 1);
            let src = (sy + sx) * 4;
            let dst = ((y * new_w + x) * 4) as usize;
            if src + 4 <= rgba.len() && dst + 4 <= out.len() {
                out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
    }
    (new_w, new_h, out)
}

/// Resize for the detection model: fit inside max dims while keeping aspect,
/// then snap each side down to a multiple of 32. DBNet's three down-samples
/// add and upsample by factors of 2, so non-multiple inputs make the final
/// Add nodes broadcast-fail.
fn resize_rgba_div32(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    const MULTIPLE: u32 = 32;
    let scale_w = max_w as f32 / width.max(1) as f32;
    let scale_h = max_h as f32 / height.max(1) as f32;
    let scale = scale_w.min(scale_h).min(1.0);
    let raw_w = ((width as f32 * scale).round() as u32).clamp(1, max_w.max(1));
    let raw_h = ((height as f32 * scale).round() as u32).clamp(1, max_h.max(1));
    // Snap down to a multiple of 32 but never below it (the model needs at
    // least one full block); a tiny source upscales to the floor instead.
    let new_w = (raw_w / MULTIPLE).max(1) * MULTIPLE;
    let new_h = (raw_h / MULTIPLE).max(1) * MULTIPLE;
    if new_w == width && new_h == height {
        return (new_w, new_h, rgba.to_vec());
    }
    let mut out = vec![0u8; (new_w * new_h * 4) as usize];
    // Scale factors for mapping destination pixels back to the source. Both
    // directions use the same mapping so the aspect stays honest even after
    // the snap-to-32 rounding.
    let inv_scale_x = width as f32 / new_w as f32;
    let inv_scale_y = height as f32 / new_h as f32;
    for y in 0..new_h {
        let sy = ((y as f32 * inv_scale_y) as usize).min(height as usize - 1) * width as usize;
        for x in 0..new_w {
            let sx = ((x as f32 * inv_scale_x) as usize).min(width as usize - 1);
            let src = (sy + sx) * 4;
            let dst = ((y * new_w + x) * 4) as usize;
            if src + 4 <= rgba.len() && dst + 4 <= out.len() {
                out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
    }
    (new_w, new_h, out)
}

#[async_trait]
impl OcrClient for LocalOcrClient {
    fn ocr_enabled(&self) -> bool {
        // Cheap metadata check so a missing model reads as disabled instead of
        // failing every capture. The live config flag gates the provider.
        self.readiness.enabled(ConfigSection::Ocr) && self.readiness.ready(ModelKind::Ocr)
    }

    fn model_id(&self) -> String {
        self.readiness.model_id()
    }

    async fn ocr(&self, png_crop: &[u8], language: &str) -> Result<OcrResponse> {
        if !self.readiness.ready(ModelKind::Ocr) {
            bail!(
                "OCR model '{}' is not installed; download it in Settings → Local models",
                self.readiness.model_id()
            );
        }
        // Hold the session lock through load and inference so a concurrent
        // call waits for the one session pair instead of loading a duplicate
        // copy of the models.
        let key = self.session_key();
        let mut slot = self.sessions.lock().await;
        if slot
            .as_ref()
            .map(|loaded| loaded.key != key)
            .unwrap_or(true)
        {
            let sessions = self.load_sessions(key.0.clone(), key.1).await?;
            *slot = Some(LoadedOcr {
                key: key.clone(),
                sessions,
            });
        }
        let LoadedOcr {
            key: loaded_key,
            sessions,
        } = slot.take().context("OCR sessions missing after load")?;
        let model_id = loaded_key.0.clone();
        let restore_key = loaded_key.clone();
        let png = png_crop.to_vec();
        let language = language.to_string();
        let joined = tokio::task::spawn_blocking(move || match Arc::try_unwrap(sessions) {
            Ok(mut sessions) => {
                let result = run_ocr(&mut sessions, &png);
                (
                    result,
                    LoadedOcr {
                        key: loaded_key,
                        sessions: Arc::new(sessions),
                    },
                )
            }
            Err(shared) => (
                Err(anyhow::anyhow!("OCR sessions are already in use")),
                LoadedOcr {
                    key: loaded_key,
                    sessions: shared,
                },
            ),
        })
        .await;
        let (result, loaded) = match joined {
            Ok(pair) => pair,
            Err(error) => {
                // Rebuild the session for the key that was taken so a
                // panicked task cannot leave the slot permanently empty.
                let sessions = self
                    .load_sessions(restore_key.0.clone(), restore_key.1)
                    .await?;
                *slot = Some(LoadedOcr {
                    key: restore_key,
                    sessions,
                });
                return Err(error).context("OCR task panicked");
            }
        };
        // Put the sessions back for the next call. Inference errors restore
        // the sessions before the error is returned.
        *slot = Some(loaded);
        drop(slot);
        let (text, confidence) = result?;
        Ok(OcrResponse {
            model_id,
            text,
            confidence,
            language,
        })
    }
}

/// Full inference over one crop: det → boxes → rec per box.
fn run_ocr(sessions: &mut OcrSessions, png_crop: &[u8]) -> Result<(String, f32)> {
    let (rgba, width, height) = decode_crop(png_crop)?;
    if width == 0 || height == 0 {
        return Ok((String::new(), 0.0));
    }
    let (prob, resized_w, resized_h) = run_det(&mut sessions.det, &rgba, width, height)?;
    let resized_boxes = boxes_from_probmap(&prob, DET_THRESHOLD, DET_UNCLIP_RATIO, DET_MIN_SIZE_PX);
    // The probability map lives in resized coordinates; map each box back to
    // the source crop before cropping the original RGBA.
    let scale_x = width as f32 / resized_w.max(1) as f32;
    let scale_y = height as f32 / resized_h.max(1) as f32;
    let boxes: Vec<TextBox> = resized_boxes
        .iter()
        .map(|b| TextBox {
            x: b.x * scale_x,
            y: b.y * scale_y,
            width: b.width * scale_x,
            height: b.height * scale_y,
        })
        .collect();
    let mut text = String::new();
    let mut confidence_total = 0.0f32;
    let mut count = 0usize;
    for box0 in &boxes {
        let (box_rgba, bw, bh) = crop_rgba_box(&rgba, width, height, box0);
        if bw == 0 || bh == 0 {
            continue;
        }
        match run_rec(&mut sessions.rec, &sessions.dict, &box_rgba, bw, bh) {
            Ok((part, confidence)) if !part.trim().is_empty() => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(part.trim());
                confidence_total += confidence;
                count += 1;
            }
            Ok(_) => {}
            Err(error) => {
                warn!(error = %error, "rec failed for one box; continuing");
            }
        }
    }
    let confidence = if count == 0 {
        0.0
    } else {
        confidence_total / count as f32
    };
    Ok((text, confidence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rec_resize_upscales_short_crops_and_fills_every_row() {
        // A crop shorter than REC_HEIGHT (10 px) must upscale to 48 rows.
        // Before the fix the resize kept 10 rows and the CHW conversion left
        // zero-filled tail rows in the tensor.
        let (width, height) = (20u32, 10u32);
        let rgba = vec![255u8; (width * height * 4) as usize];
        let (w, h, resized) = resize_rgba(&rgba, width, height, 96, REC_HEIGHT);
        assert_eq!(h, REC_HEIGHT);
        assert_eq!(resized.len(), (w * h * 4) as usize);
        let chw = rgba_to_chw_normalized(&resized, w as usize, h as usize);
        assert_eq!(chw.len(), 3 * w as usize * h as usize);
        // White source pixels normalize to 1.0. Any row read past the short
        // buffer would be 0.0, so all-ones proves every row was filled.
        assert!(chw.iter().all(|v| (*v - 1.0).abs() < f32::EPSILON));
    }

    #[test]
    fn rec_resize_keeps_fixed_height_for_wide_short_crops() {
        // A 1000x10 line would exceed the old 4096 width clamp and shrink to
        // about 41 rows. It must stay 48 rows while keeping the wide input.
        let (width, height) = (1000u32, 10u32);
        let (target_w, target_h) = rec_input_size(width, height);
        assert_eq!(target_h, REC_HEIGHT);
        let rgba = vec![255u8; (width * height * 4) as usize];
        let (w, h, resized) = resize_rgba(&rgba, width, height, target_w, target_h);
        assert_eq!(h, REC_HEIGHT);
        assert_eq!(w, 4800);
        assert_eq!(resized.len(), (w * h * 4) as usize);
    }
}
