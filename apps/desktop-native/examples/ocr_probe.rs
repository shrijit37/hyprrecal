use anyhow::{Context, Result};
use hyprrecal_desktop_native::adapters::{local_embeddings::ort_environment, ocr_post};
use ndarray::Array2;
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;
use std::sync::Arc;

fn decode_png(path: &Path) -> Result<(Vec<u8>, u32, u32)> {
    let file = std::fs::File::open(path)?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for c in bytes.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        other => anyhow::bail!("unsupported color type {other:?}"),
    };
    Ok((rgba, info.width, info.height))
}

#[derive(Clone, Copy)]
enum Resample {
    Nearest,
    Bilinear,
}

fn resize(rgba: &[u8], width: u32, height: u32, new_w: u32, new_h: u32, mode: Resample) -> Vec<u8> {
    let mut out = vec![0u8; (new_w * new_h * 4) as usize];
    match mode {
        Resample::Nearest => {
            for y in 0..new_h {
                let sy =
                    ((y as f32 * height as f32 / new_h as f32) as usize).min(height as usize - 1);
                for x in 0..new_w {
                    let sx =
                        ((x as f32 * width as f32 / new_w as f32) as usize).min(width as usize - 1);
                    let src = (sy * width as usize + sx) * 4;
                    let dst = ((y * new_w + x) * 4) as usize;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
        }
        Resample::Bilinear => {
            for y in 0..new_h {
                let fy = (y as f32 + 0.5) * height as f32 / new_h as f32 - 0.5;
                let y0 = fy.floor().max(0.0) as usize;
                let y1 = (y0 + 1).min(height as usize - 1);
                let wy = (fy - fy.floor()).clamp(0.0, 1.0);
                for x in 0..new_w {
                    let fx = (x as f32 + 0.5) * width as f32 / new_w as f32 - 0.5;
                    let x0 = fx.floor().max(0.0) as usize;
                    let x1 = (x0 + 1).min(width as usize - 1);
                    let wx = (fx - fx.floor()).clamp(0.0, 1.0);
                    let p = |xx: usize, yy: usize, c: usize| -> f32 {
                        rgba[(yy * width as usize + xx) * 4 + c] as f32
                    };
                    let dst = ((y * new_w + x) * 4) as usize;
                    for c in 0..4 {
                        let v = p(x0, y0, c) * (1.0 - wx) * (1.0 - wy)
                            + p(x1, y0, c) * wx * (1.0 - wy)
                            + p(x0, y1, c) * (1.0 - wx) * wy
                            + p(x1, y1, c) * wx * wy;
                        out[dst + c] = v.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
    out
}

fn chw(rgba: &[u8], w: usize, h: usize, rgb: bool, imagenet: bool) -> Vec<f32> {
    let pixels = w * h;
    let mut out = vec![0f32; pixels * 3];
    let mean = [0.485f32, 0.456, 0.406];
    let std = [0.229f32, 0.224, 0.225];
    for (i, c) in rgba.as_chunks::<4>().0.iter().enumerate().take(pixels) {
        // channel order: 0=B,1=G,2=R for BGR; else RGB
        let vals = if rgb {
            [c[0], c[1], c[2]]
        } else {
            [c[2], c[1], c[0]]
        };
        for k in 0..3 {
            out[k * pixels + i] = if imagenet {
                (vals[k] as f32 / 255.0 - mean[k]) / std[k]
            } else {
                (vals[k] as f32 / 255.0 - 0.5) / 0.5
            };
        }
    }
    out
}

fn det(
    session: &mut Session,
    rgba: &[u8],
    width: u32,
    height: u32,
    resample: Resample,
    rgb: bool,
    imagenet: bool,
) -> Result<(Array2<f32>, u32, u32)> {
    const MAX: f32 = 960.0;
    let scale_w = MAX / width as f32;
    let scale_h = MAX / height as f32;
    let scale = scale_w.min(scale_h).min(1.0);
    let raw_w = ((width as f32 * scale).round() as u32).clamp(32, 960);
    let raw_h = ((height as f32 * scale).round() as u32).clamp(32, 960);
    let new_w = (raw_w / 32).max(1) * 32;
    let new_h = (raw_h / 32).max(1) * 32;
    let resized = resize(rgba, width, height, new_w, new_h, resample);
    let data = chw(&resized, new_w as usize, new_h as usize, rgb, imagenet);
    let tensor = Tensor::from_array((vec![1i64, 3, new_h as i64, new_w as i64], data))?;
    let outputs = session.run(ort::inputs!["x" => tensor])?;
    let (_, value) = outputs.into_iter().next().context("no det output")?;
    let view = value.try_extract_array::<f32>()?;
    let dims: Vec<usize> = view.shape().to_vec();
    let (h, w) = match dims.len() {
        4 => (dims[2], dims[3]),
        3 => (dims[1], dims[2]),
        _ => (dims[0], dims[1]),
    };
    let flat: Vec<f32> = view.iter().copied().collect();
    let off = flat.len() - h * w;
    Ok((
        Array2::from_shape_vec((h, w), flat[off..].to_vec())?,
        new_w,
        new_h,
    ))
}

fn rec(
    session: &mut Session,
    dict: &[String],
    rgba: &[u8],
    width: u32,
    height: u32,
    resample: Resample,
    rgb: bool,
) -> Result<String> {
    let target_h = 48u32;
    let scale = target_h as f32 / height.max(1) as f32;
    let target_w = ((width as f32 * scale).ceil() as u32).max(1);
    let resized = resize(rgba, width, height, target_w, target_h, resample);
    let data = chw(&resized, target_w as usize, target_h as usize, rgb, false);
    let tensor = Tensor::from_array((vec![1i64, 3, target_h as i64, target_w as i64], data))?;
    let outputs = session.run(ort::inputs!["x" => tensor])?;
    let (_, value) = outputs.into_iter().next().context("no rec output")?;
    let view = value.try_extract_array::<f32>()?;
    let dims: Vec<usize> = view.shape().to_vec();
    let (seq, classes) = match dims.len() {
        3 => (dims[1], dims[2]),
        _ => (dims[0], dims[1]),
    };
    if classes != dict.len() + 2 {
        anyhow::bail!("rec classes {classes} vs dict {}", dict.len() + 2);
    }
    let flat: Vec<f32> = view.iter().copied().collect();
    let off = flat.len() - seq * classes;
    let frames: Vec<Vec<f32>> = (0..seq)
        .map(|t| flat[off + t * classes..off + (t + 1) * classes].to_vec())
        .collect();
    Ok(ocr_post::ctc_decode(&frames, dict).0)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let data_dir = Path::new(&args[1]);
    let png_path = Path::new(&args[2]);
    let env = ort_environment(data_dir)?;
    let model_dir = data_dir.join("data/models");
    let det_bytes = std::fs::read(model_dir.join("ppocr-en-mobile/det.onnx"))?;
    let rec_bytes = std::fs::read(model_dir.join("ppocr-en-mobile/rec.onnx"))?;
    let dict_raw = std::fs::read(model_dir.join("ppocr-en-mobile/dict.txt"))?;
    let dict: Vec<String> = String::from_utf8_lossy(&dict_raw)
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let load = |bytes: &[u8]| -> Result<Arc<Session>> {
        Ok(Arc::new(
            Session::builder(&env)?
                .with_intra_threads(2)?
                .commit_from_memory(bytes)?,
        ))
    };
    let _ = load;
    let (rgba, width, height) = decode_png(png_path)?;
    println!("crop {width}x{height} {}", png_path.display());
    let variants: [(&str, Resample, bool, bool); 6] = [
        (
            "current: NN BGR [-1,1] det [-1,1]",
            Resample::Nearest,
            false,
            false,
        ),
        (
            "bilinear BGR [-1,1] det [-1,1]",
            Resample::Bilinear,
            false,
            false,
        ),
        ("bilinear BGR det imagenet", Resample::Bilinear, false, true),
        ("bilinear RGB det imagenet", Resample::Bilinear, true, true),
        ("exact det NN BGR fixed32", Resample::Nearest, false, false),
        (
            "bilinear BGR imagenet det rec imagenet?",
            Resample::Bilinear,
            false,
            true,
        ),
    ];
    for (label, resample, rgb, det_imagenet) in variants {
        let mut det_session = Session::builder(&env)?
            .with_intra_threads(2)?
            .commit_from_memory(&det_bytes)?;
        let mut rec_session = Session::builder(&env)?
            .with_intra_threads(2)?
            .commit_from_memory(&rec_bytes)?;
        let (prob, rw, rh) = det(
            &mut det_session,
            &rgba,
            width,
            height,
            resample,
            rgb,
            det_imagenet,
        )?;
        let boxes = ocr_post::boxes_from_probmap(&prob, 0.3, 1.5, 3);
        let sx = width as f32 / rw as f32;
        let sy = height as f32 / rh as f32;
        let mut lines = Vec::new();
        for b in &boxes {
            let b = ocr_post::TextBox {
                x: b.x * sx,
                y: b.y * sy,
                width: b.width * sx,
                height: b.height * sy,
            };
            let (rgba_box, bw, bh) = crop_rgba_box_wrap(&rgba, width, height, &b);
            if bw == 0 || bh == 0 {
                continue;
            }
            if let Ok(text) = rec(&mut rec_session, &dict, &rgba_box, bw, bh, resample, rgb) {
                if !text.trim().is_empty() {
                    lines.push(text);
                }
            }
        }
        println!("== {label}\n{}", lines.join(" | "));
    }
    Ok(())
}

fn crop_rgba_box_wrap(
    rgba: &[u8],
    width: u32,
    height: u32,
    b: &ocr_post::TextBox,
) -> (Vec<u8>, u32, u32) {
    ocr_post::crop_rgba_box(rgba, width, height, b)
}
