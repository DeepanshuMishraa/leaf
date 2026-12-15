//! Triangle filtering for pictures, document images and visible crops. Keep
//! one row of floating-point samples instead of a full intermediate image.

use image::{GenericImageView, RgbaImage, SubImage};

pub fn fit_width(pixels: RgbaImage, width: u32) -> RgbaImage {
    let width = width.max(1);
    if pixels.width() <= width {
        return pixels;
    }
    let height = (pixels.height() as u64 * width as u64 / pixels.width() as u64).max(1) as u32;
    resize(
        &pixels.view(0, 0, pixels.width(), pixels.height()),
        (width, height),
    )
}

/// The first source pixel and the weights around an output pixel's center.
/// Keep the sample order and rounding of `image`'s triangle filter.
fn weights(source: u32, target: u32, at: u32, out: &mut Vec<f32>) -> usize {
    let ratio = source as f32 / target as f32;
    let radius = ratio.max(1.0);
    let center = (at as f32 + 0.5) * ratio;
    let start = ((center - radius).floor() as u32).min(source - 1);
    let end = ((center + radius).ceil() as u32).clamp(start + 1, source);
    let base = out.len();
    out.extend((start..end).map(|i| {
        let distance = (i as f32 - (center - 0.5)) / radius;
        (1.0 - distance.abs()).max(0.0)
    }));
    let total: f32 = out[base..].iter().sum();
    for weight in &mut out[base..] {
        *weight /= total;
    }
    start as usize
}

pub fn resize(crop: &SubImage<&RgbaImage>, (width, height): (u32, u32)) -> RgbaImage {
    if crop.dimensions() == (width, height) {
        return crop.to_image();
    }
    let image = crop.inner();
    let mut output = RgbaImage::new(width, height);
    let _ = output.set_color_space(image.color_space());
    if crop.width() == 0 || crop.height() == 0 || width == 0 || height == 0 {
        return output;
    }
    let (left, top) = crop.offsets();
    let stride = image.width() as usize * 4;
    let mut horizontal = Vec::with_capacity(crop.width().max(width) as usize * 3);
    let columns: Vec<_> = (0..width)
        .map(|x| {
            let start = horizontal.len();
            let first = weights(crop.width(), width, x, &mut horizontal);
            (first, start..horizontal.len())
        })
        .collect();
    let mut row = vec![[0.0; 4]; crop.width() as usize];
    let mut vertical = Vec::new();
    for (y, dest) in output.rows_mut().enumerate() {
        vertical.clear();
        let first = weights(crop.height(), height, y as u32, &mut vertical);
        let rows = image.as_raw()[(top as usize + first) * stride..].chunks_exact(stride);
        row.fill([0.0; 4]);
        for (bytes, weight) in rows.zip(&vertical) {
            let (pixels, _) = bytes[left as usize * 4..].as_chunks::<4>();
            for (sample, pixel) in row.iter_mut().zip(pixels) {
                for c in 0..4 {
                    sample[c] += f32::from(pixel[c]) * weight;
                }
            }
        }
        for (pixel, (first, kernel)) in dest.zip(&columns) {
            let mut color = [0.0_f32; 4];
            for (sample, weight) in row[*first..].iter().zip(&horizontal[kernel.clone()]) {
                for c in 0..4 {
                    color[c] += sample[c] * weight;
                }
            }
            pixel.0 = color.map(|value| value.round() as u8);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_crops_shrink_and_grow_like_the_original_triangle_filter() {
        let pixels = RgbaImage::from_fn(47, 31, |x, y| {
            image::Rgba([x as u8, y as u8, (x * y) as u8, (31 * x + y) as u8])
        });
        for crop in [
            pixels.view(2, 7, 37, 24),
            pixels.view(46, 0, 1, 31),
            pixels.view(0, 30, 47, 1),
        ] {
            for size in [(1, 1), (9, 11), (57, 15), (68, 47), crop.dimensions()] {
                let original = image::imageops::resize(
                    &crop.to_image(),
                    size.0,
                    size.1,
                    image::imageops::FilterType::Triangle,
                );
                assert_eq!(resize(&crop, size), original);
            }
        }
    }
}
