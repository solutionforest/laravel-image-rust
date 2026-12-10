//! MIT-compatible perceptual 8-bit palette quantization for PNG output.
//!
//! Lossy PNG (`q < 100` and `q=auto*`) is reduced to a ≤256 colour palette with
//! a median-cut quantizer and Floyd–Steinberg dithering, then encoded as an
//! indexed PNG with best-effort DEFLATE and adaptive row filtering. Fully
//! lossless PNG stays at 32-bit RGBA (`q == 100`).
//!
//! The quantizer is implemented in-tree (no GPL `libimagequant`) so the default
//! build stays dependency-light and licence-clean.

use std::collections::HashMap;

use image::RgbaImage;

use crate::Error;

/// Bits per channel used for the median-cut histogram (16 levels per channel).
const HIST_BITS: u32 = 4;
const HIST_LEVELS: usize = 1 << HIST_BITS;
const SHIFTS: [u32; 4] = [12, 8, 4, 0];

/// A quantized image: an RGBA palette plus one index per source pixel.
pub(crate) struct Quantized {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) palette: Vec<[u8; 4]>,
    pub(crate) indices: Vec<u8>,
}

/// A histogram bucket and its accumulated exact channel sums.
struct Bin {
    center: [u8; 4],
    count: u64,
    sum: [u64; 4],
}

/// Maps `quality` (`1..=100`) to a palette size; lower quality keeps fewer colours.
pub(crate) fn palette_size(quality: u8) -> usize {
    let q = usize::from(quality.clamp(1, 99));
    (q * 256 / 100).clamp(16, 256)
}

/// Quantizes `src` to at most `max_colors` perceptually selected colours.
pub(crate) fn quantize(src: &RgbaImage, max_colors: usize) -> Quantized {
    let (width, height) = src.dimensions();
    let max_colors = max_colors.clamp(1, 256);
    let mut counts = vec![0_u64; HIST_LEVELS.pow(4)];
    let mut sums = vec![0_u64; HIST_LEVELS.pow(4) * 4];

    for px in src.pixels() {
        let bin = bin_index(px.0);
        counts[bin] += 1;
        for (channel, value) in px.0.iter().enumerate() {
            // Histogram sizes are tiny (64K buckets); the index is proven in range above.
            if let Some(slot) = sums.get_mut(bin * 4 + channel) {
                *slot += u64::from(*value);
            }
        }
    }

    let bins = build_bins(&counts, &sums);
    let mut palette = median_cut(bins, max_colors);
    if src.pixels().any(|px| px.0[3] == 0) && !palette.iter().any(|color| color[3] == 0) {
        if palette.len() < 256 {
            palette.push([0, 0, 0, 0]);
        } else if let Some(last) = palette.last_mut() {
            *last = [0, 0, 0, 0];
        }
    }
    let indices = map_indices(src, &palette);
    Quantized {
        width,
        height,
        palette,
        indices,
    }
}

fn bin_index(px: [u8; 4]) -> usize {
    px.iter()
        .enumerate()
        .map(|(channel, value)| usize::from(value >> (8 - HIST_BITS)) << SHIFTS[channel])
        .sum()
}

fn build_bins(counts: &[u64], sums: &[u64]) -> Vec<Bin> {
    let mut bins = Vec::new();
    for (index, &count) in counts.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let mut center = [0_u8; 4];
        let mut sum = [0_u64; 4];
        for channel in 0..4 {
            let accumulator = sums[index * 4 + channel];
            sum[channel] = accumulator;
            let average = accumulator / count.max(1);
            center[channel] = u8::try_from(average.min(255)).unwrap_or(255);
        }
        bins.push(Bin { center, count, sum });
    }
    bins
}

fn widest_channel(bins: &[Bin]) -> usize {
    let mut best_channel = 0;
    let mut best_range = 0_u16;
    for channel in 0..4 {
        let mut low = u8::MAX;
        let mut high = 0_u8;
        for bin in bins {
            low = low.min(bin.center[channel]);
            high = high.max(bin.center[channel]);
        }
        let range = u16::from(high - low);
        if range >= best_range {
            best_range = range;
            best_channel = channel;
        }
    }
    best_channel
}

fn median_cut(mut bins: Vec<Bin>, max_colors: usize) -> Vec<[u8; 4]> {
    if bins.is_empty() {
        return vec![[0, 0, 0, 0]];
    }
    let mut ranges: Vec<(usize, usize)> = vec![(0, bins.len())];
    while ranges.len() < max_colors {
        let mut target: Option<usize> = None;
        let mut largest = 0_u16;
        for (position, &(start, end)) in ranges.iter().enumerate() {
            if end.saturating_sub(start) < 2 {
                continue;
            }
            let channel = widest_channel(&bins[start..end]);
            let range = channel_range(&bins[start..end], channel);
            if range > largest {
                largest = range;
                target = Some(position);
            }
        }
        let Some(position) = target else {
            break;
        };
        let (start, end) = ranges[position];
        let channel = widest_channel(&bins[start..end]);
        bins[start..end].sort_unstable_by_key(|bin| bin.center[channel]);
        let total: u64 = bins[start..end].iter().map(|bin| bin.count).sum();
        let mut accumulated = 0_u64;
        let mut split = end - 1;
        for (offset, bin) in bins[start..end].iter().enumerate() {
            accumulated += bin.count;
            if accumulated * 2 >= total {
                split = (start + offset + 1).clamp(start + 1, end - 1);
                break;
            }
        }
        ranges[position] = (start, split);
        ranges.push((split, end));
    }

    ranges
        .iter()
        .map(|&(start, end)| box_average(&bins[start..end]))
        .collect()
}

fn channel_range(bins: &[Bin], channel: usize) -> u16 {
    let mut low = u8::MAX;
    let mut high = 0_u8;
    for bin in bins {
        low = low.min(bin.center[channel]);
        high = high.max(bin.center[channel]);
    }
    u16::from(high.saturating_sub(low))
}

fn box_average(bins: &[Bin]) -> [u8; 4] {
    let mut total = 0_u64;
    let mut sum = [0_u64; 4];
    for bin in bins {
        total += bin.count;
        for (slot, value) in sum.iter_mut().zip(bin.sum.iter()) {
            *slot += *value;
        }
    }
    if total == 0 {
        return [0, 0, 0, 0];
    }
    let mut color = [0_u8; 4];
    for (slot, value) in color.iter_mut().zip(sum.iter()) {
        let average = value / total;
        *slot = u8::try_from(average.min(255)).unwrap_or(255);
    }
    color
}

fn nearest(palette: &[[u8; 4]], target: [u8; 4]) -> u8 {
    let mut best = 0_usize;
    let mut best_distance = u32::MAX;
    for (index, color) in palette.iter().enumerate() {
        let mut distance = 0_u32;
        for channel in 0..4 {
            let delta = i32::from(target[channel]) - i32::from(color[channel]);
            distance += u32::try_from(delta * delta).unwrap_or(u32::MAX / 4);
        }
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    u8::try_from(best).unwrap_or(0)
}

#[allow(clippy::suboptimal_flops)]
fn map_indices(src: &RgbaImage, palette: &[[u8; 4]]) -> Vec<u8> {
    let (width, height) = src.dimensions();
    let width_usize = width as usize;
    let mut indices = vec![0_u8; width_usize * height as usize];
    let mut cache: HashMap<u32, u8> = HashMap::new();
    let opaque = src.pixels().all(|px| px.0[3] == 255);
    if opaque {
        let mut current = vec![[0_f32; 3]; width_usize + 2];
        let mut next = vec![[0_f32; 3]; width_usize + 2];
        for y in 0..height as usize {
            for x in 0..width_usize {
                let px = src.get_pixel(x as u32, y as u32).0;
                let mut target = [px[0], px[1], px[2]];
                for channel in 0..3 {
                    let value = f32::from(target[channel]) + current[x + 1][channel];
                    target[channel] = value.clamp(0.0, 255.0).round() as u8;
                }
                let key = cache_key([target[0], target[1], target[2], px[3]]);
                let index = *cache
                    .entry(key)
                    .or_insert_with(|| nearest(palette, [target[0], target[1], target[2], 255]));
                indices[y * width_usize + x] = index;
                let chosen = palette[usize::from(index)];
                for channel in 0..3 {
                    let error = f32::from(target[channel]) - f32::from(chosen[channel]);
                    current[x + 2][channel] += error * (7.0 / 16.0);
                    next[x][channel] += error * (3.0 / 16.0);
                    next[x + 1][channel] += error * (5.0 / 16.0);
                    next[x + 2][channel] += error * (1.0 / 16.0);
                }
            }
            core::mem::swap(&mut current, &mut next);
            next.fill([0.0; 3]);
        }
        return indices;
    }

    let transparent = palette.iter().position(|color| color[3] == 0);
    for y in 0..height {
        for x in 0..width {
            let px = src.get_pixel(x, y).0;
            if px[3] == 0
                && let Some(index) = transparent
            {
                indices[y as usize * width_usize + x as usize] = u8::try_from(index).unwrap_or(0);
                continue;
            }
            let key = cache_key(px);
            let index = *cache.entry(key).or_insert_with(|| nearest(palette, px));
            indices[y as usize * width_usize + x as usize] = index;
        }
    }
    indices
}

fn cache_key(px: [u8; 4]) -> u32 {
    (u32::from(px[0] >> 2) << 18)
        | (u32::from(px[1] >> 2) << 12)
        | (u32::from(px[2] >> 2) << 6)
        | u32::from(px[3] >> 2)
}

/// Encodes `src` as an indexed PNG using `max_colors` palette entries.
///
/// # Errors
///
/// Returns [`Error::Encode`] when the PNG container cannot be written.
pub(crate) fn encode_indexed_png(src: &RgbaImage, max_colors: usize) -> Result<Vec<u8>, Error> {
    let quantized = quantize(src, max_colors);
    let mut palette_rgb = Vec::with_capacity(quantized.palette.len() * 3);
    let mut alpha = Vec::with_capacity(quantized.palette.len());
    let mut has_alpha = false;
    for color in &quantized.palette {
        palette_rgb.extend_from_slice(&color[0..3]);
        alpha.push(color[3]);
        has_alpha |= color[3] != 255;
    }

    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, quantized.width, quantized.height);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(palette_rgb);
        if has_alpha {
            encoder.set_trns(alpha);
        }
        encoder.set_compression(png::Compression::High);
        encoder.set_filter(png::Filter::Adaptive);
        let mut writer = encoder
            .write_header()
            .map_err(|e| Error::Encode(e.to_string()))?;
        writer
            .write_image_data(&quantized.indices)
            .map_err(|e| Error::Encode(e.to_string()))?;
    }
    Ok(output)
}
