//! PP-OCR post-processing: DBNet box extraction, CTC decoding, and crop
//! preprocessing. Pure functions over plain data so they unit test without
//! ONNX Runtime.

use ndarray::Array2;

/// One text box in crop pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Bounding rectangle and foreground pixel count for one component.
#[derive(Debug, Clone, Copy)]
struct ComponentStats {
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
    area: u64,
}

impl TextBox {
    fn perimeter(&self) -> f32 {
        2.0 * (self.width.max(0.0) + self.height.max(0.0))
    }

    fn expand(&self, by: f32) -> TextBox {
        TextBox {
            x: self.x - by,
            y: self.y - by,
            width: self.width + 2.0 * by,
            height: self.height + 2.0 * by,
        }
    }

    fn clamp_to(&self, width: u32, height: u32) -> Option<TextBox> {
        let left = self.x.floor().max(0.0) as i64;
        let top = self.y.floor().max(0.0) as i64;
        let right = (self.x + self.width).ceil().min(width as f32) as i64;
        let bottom = (self.y + self.height).ceil().min(height as f32) as i64;
        if right <= left || bottom <= top {
            return None;
        }
        Some(TextBox {
            x: left as f32,
            y: top as f32,
            width: (right - left) as f32,
            height: (bottom - top) as f32,
        })
    }
}

/// Extract text boxes from a DBNet probability map (`[H, W]`, values 0..1).
/// Binarize at `threshold`, find connected components, unclip each box by
/// `unclip_ratio * area / perimeter`, and drop boxes below `min_size`.
pub fn boxes_from_probmap(
    prob: &Array2<f32>,
    threshold: f32,
    unclip_ratio: f32,
    min_size: u32,
) -> Vec<TextBox> {
    let (height, width) = prob.dim();
    let mut mask = vec![false; height * width];
    for (index, value) in prob.iter().enumerate() {
        mask[index] = *value >= threshold;
    }
    let labels = label_components(&mask, width, height);
    let mut boxes = Vec::new();
    for component in labels {
        boxes.extend(box_for_component(
            component,
            width,
            height,
            unclip_ratio,
            min_size,
        ));
    }
    boxes
}

/// Turn one component's bounding rect into a clamped, unclipped text box.
fn box_for_component(
    component: ComponentStats,
    width: usize,
    height: usize,
    unclip_ratio: f32,
    min_size: u32,
) -> Option<TextBox> {
    let rect = TextBox {
        x: component.min_x as f32,
        y: component.min_y as f32,
        width: (component.max_x - component.min_x + 1) as f32,
        height: (component.max_y - component.min_y + 1) as f32,
    };
    // Unclip: shrink/grow by area/perimeter so thin strokes survive. The
    // min-size filter applies to the raw component, before unclip grows it.
    if (rect.width as u32) < min_size || (rect.height as u32) < min_size {
        return None;
    }
    let offset = component.area as f32 / rect.perimeter().max(1.0) * unclip_ratio;
    let unclipped = rect.expand(offset);
    let clamped = unclipped.clamp_to(width as u32, height as u32)?;
    Some(clamped)
}

/// 8-connected component labeling over a binary mask. Returns per-component
/// bounding boxes and foreground pixel counts in one pass over each pixel.
fn label_components(mask: &[bool], width: usize, height: usize) -> Vec<ComponentStats> {
    let mut ids = vec![0u32; width * height];
    let mut components = Vec::new();
    let mut queue = Vec::new();
    for start in 0..width * height {
        if !mask[start] || ids[start] != 0 {
            continue;
        }
        let count = (components.len() + 1) as u32;
        ids[start] = count;
        queue.clear();
        queue.push(start);
        let start_x = start % width;
        let start_y = start / width;
        let mut stats = ComponentStats {
            min_x: start_x,
            min_y: start_y,
            max_x: start_x,
            max_y: start_y,
            area: 0,
        };
        while let Some(index) = queue.pop() {
            let y = index / width;
            let x = index % width;
            stats.min_x = stats.min_x.min(x);
            stats.min_y = stats.min_y.min(y);
            stats.max_x = stats.max_x.max(x);
            stats.max_y = stats.max_y.max(y);
            stats.area += 1;
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i64 + dx;
                    let ny = y as i64 + dy;
                    if nx < 0 || ny < 0 || nx >= width as i64 || ny >= height as i64 {
                        continue;
                    }
                    let neighbor = ny as usize * width + nx as usize;
                    if mask[neighbor] && ids[neighbor] == 0 {
                        ids[neighbor] = count;
                        queue.push(neighbor);
                    }
                }
            }
        }
        components.push(stats);
    }
    components
}

/// Crop one box out of an RGBA buffer with nearest sampling. Returns the
/// cropped pixels and their dimensions.
pub fn crop_rgba_box(rgba: &[u8], width: u32, height: u32, box0: &TextBox) -> (Vec<u8>, u32, u32) {
    let left = box0.x.floor().max(0.0) as i64;
    let top = box0.y.floor().max(0.0) as i64;
    let right = (box0.x + box0.width).ceil().min(width as f32) as i64;
    let bottom = (box0.y + box0.height).ceil().min(height as f32) as i64;
    let w = (right - left).max(0) as u32;
    let h = (bottom - top).max(0) as u32;
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let sy = (top + y as i64) as usize * width as usize;
        for x in 0..w {
            let sx = (left + x as i64) as usize;
            let src = (sy + sx) * 4;
            let dst = ((y * w + x) * 4) as usize;
            if src + 4 <= rgba.len() && dst + 4 <= out.len() {
                out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
    }
    (out, w, h)
}

/// CTC greedy decode over one `[seq, classes]` row set. Index 0 is the blank;
/// dict lines map to classes 1..=n; class n+1 is the space character (the
/// PP-OCR dictionary layout). Repeated frames collapse; blanks separate.
pub fn ctc_decode(frames: &[Vec<f32>], dict: &[String]) -> (String, f32) {
    let space_class = dict.len() + 1;
    let mut text = String::new();
    let mut total = 0.0f32;
    let mut chosen = 0usize;
    let mut last_class = 0usize;
    for frame in frames {
        let (class, confidence) = frame
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(class, confidence)| (class, *confidence))
            .unwrap_or((0, 0.0));
        if class != 0 && class != last_class {
            if class == space_class {
                text.push(' ');
            } else if let Some(character) = dict.get(class - 1) {
                text.push_str(character);
            }
            total += confidence;
            chosen += 1;
        }
        last_class = class;
    }
    if chosen == 0 {
        (String::new(), 0.0)
    } else {
        (text, total / chosen as f32)
    }
}

/// Rec/det input preprocessing: RGBA8 pixels to channel-first (CHW) f32 data
/// in BGR order (the OpenCV convention PP-OCR models were trained with),
/// normalized as `(x / 255 - 0.5) / 0.5`.
pub fn rgba_to_chw_normalized(rgba: &[u8], width: usize, height: usize) -> Vec<f32> {
    let pixels = width * height;
    let mut out = vec![0f32; pixels * 3];
    // Channel planes: B, G, R (RGBA source reversed per pixel).
    for (index, chunk) in rgba.as_chunks::<4>().0.iter().enumerate().take(pixels) {
        let (r, g, b) = (chunk[0], chunk[1], chunk[2]);
        out[index] = (b as f32 / 255.0 - 0.5) / 0.5;
        out[pixels + index] = (g as f32 / 255.0 - 0.5) / 0.5;
        out[pixels * 2 + index] = (r as f32 / 255.0 - 0.5) / 0.5;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array2;

    #[test]
    fn finds_one_box_around_a_block() {
        let mut prob = Array2::<f32>::zeros((20, 30));
        for y in 5..12 {
            for x in 8..20 {
                prob[[y, x]] = 0.9;
            }
        }
        let boxes = boxes_from_probmap(&prob, 0.3, 1.5, 3);
        assert_eq!(boxes.len(), 1, "one text box expected: {boxes:?}");
        let box0 = boxes[0];
        assert!(box0.x <= 8.0 && box0.y <= 5.0, "unclipped out: {box0:?}");
        assert!(
            box0.x + box0.width >= 20.0 && box0.y + box0.height >= 12.0,
            "box must cover the block: {box0:?}"
        );
        assert!(box0.x + box0.width <= 30.0 && box0.y + box0.height <= 20.0);
    }

    #[test]
    fn empty_map_gives_no_boxes() {
        let prob = Array2::<f32>::zeros((10, 10));
        assert!(boxes_from_probmap(&prob, 0.3, 1.5, 3).is_empty());
    }

    #[test]
    fn finds_separate_boxes_for_multiple_components() {
        let mut prob = Array2::<f32>::zeros((30, 60));
        for y in 2..8 {
            for x in 3..15 {
                prob[[y, x]] = 1.0;
            }
        }
        for y in 16..24 {
            for x in 35..55 {
                prob[[y, x]] = 1.0;
            }
        }
        let boxes = boxes_from_probmap(&prob, 0.3, 1.5, 3);
        assert_eq!(boxes.len(), 2, "{boxes:?}");
        assert!(boxes[0].x <= 3.0 && boxes[0].y <= 2.0, "{:?}", boxes[0]);
        assert!(
            boxes[0].x + boxes[0].width >= 15.0 && boxes[0].y + boxes[0].height >= 8.0,
            "{:?}",
            boxes[0]
        );
        assert!(boxes[1].x <= 35.0 && boxes[1].y <= 16.0, "{:?}", boxes[1]);
        assert!(
            boxes[1].x + boxes[1].width >= 55.0 && boxes[1].y + boxes[1].height >= 24.0,
            "{:?}",
            boxes[1]
        );
    }

    #[test]
    fn tiny_boxes_are_filtered() {
        let mut prob = Array2::<f32>::zeros((10, 10));
        prob[[3, 3]] = 1.0;
        assert!(boxes_from_probmap(&prob, 0.3, 1.5, 3).is_empty());
    }

    #[test]
    fn ctc_collapses_repeats_and_skips_blanks() {
        let dict = vec!["a".to_string(), "b".to_string()];
        // classes: 0=blank, 1=a, 2=b, 3=space
        let frames = vec![
            vec![0.1, 0.9, 0.0, 0.0], // a
            vec![0.1, 0.9, 0.0, 0.0], // a (repeat, collapsed)
            vec![0.9, 0.0, 0.0, 0.1], // blank
            vec![0.0, 0.0, 0.9, 0.1], // b
            vec![0.9, 0.0, 0.0, 0.1], // blank
        ];
        let (text, confidence) = ctc_decode(&frames, &dict);
        assert_eq!(text, "ab");
        assert!((confidence - 0.9).abs() < 1e-6, "{confidence}");
    }

    #[test]
    fn ctc_space_class_emits_space() {
        let dict = vec!["x".to_string()];
        // classes: 0=blank, 1=x, 2=space
        let frames = vec![
            vec![0.0, 0.9, 0.1], // x
            vec![0.0, 0.1, 0.9], // space
            vec![0.0, 0.9, 0.1], // x
        ];
        let (text, _) = ctc_decode(&frames, &dict);
        assert_eq!(text, "x x");
    }

    #[test]
    fn ctc_all_blank_gives_empty() {
        let dict = vec!["x".to_string()];
        let frames = vec![vec![1.0, 0.0, 0.0], vec![1.0, 0.0, 0.0]];
        let (text, confidence) = ctc_decode(&frames, &dict);
        assert!(text.is_empty());
        assert_eq!(confidence, 0.0);
    }

    #[test]
    fn rgba_to_chw_orders_channels_and_normalizes() {
        // One pixel: R=0, G=128, B=255.
        let out = rgba_to_chw_normalized(&[0, 128, 255, 255], 1, 1);
        assert_eq!(out.len(), 3);
        // B plane first: (255/255 - 0.5)/0.5 = 1.0
        assert!((out[0] - 1.0).abs() < 1e-6, "B: {}", out[0]);
        // G plane: (128/255 - 0.5)/0.5 ≈ 0.004
        assert!((out[1] - (128.0 / 255.0 * 2.0 - 1.0)).abs() < 1e-3);
        // R plane: (0/255 - 0.5)/0.5 = -1.0
        assert!((out[2] + 1.0).abs() < 1e-6, "R: {}", out[2]);
    }

    #[test]
    fn rgba_to_chw_handles_multiple_pixels() {
        // Two pixels: (R0,G0,B0), (R1,G1,B1) -> [B0,B1, G0,G1, R0,R1]
        let out = rgba_to_chw_normalized(&[10, 20, 30, 255, 40, 50, 60, 255], 2, 1);
        assert_eq!(out.len(), 6);
        let norm = |v: u8| (v as f32 / 255.0 - 0.5) / 0.5;
        assert!((out[0] - norm(30)).abs() < 1e-6);
        assert!((out[1] - norm(60)).abs() < 1e-6);
        assert!((out[2] - norm(20)).abs() < 1e-6);
        assert!((out[3] - norm(50)).abs() < 1e-6);
        assert!((out[4] - norm(10)).abs() < 1e-6);
        assert!((out[5] - norm(40)).abs() < 1e-6);
    }
}
