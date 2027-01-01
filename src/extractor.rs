use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use crate::assets::AssetManager;
use crate::unity_version::{UnityVersion, UnityVersionType};
use crate::value::UnityValue;
use crate::spine_variant::{material_overrides, tex_env_textures, variant_mask_name, variant_skeleton_name};
use crate::export_common as common;
use crate::classes::TryFromUnityValue;

const XBOX360_PLATFORM: i32 = 11;

const BIG_ENDIAN_PLATFORMS: [i32; 4] = [3, 10, XBOX360_PLATFORM, 30];

const TUANJIE_IMAGE_FORMATS: UnityVersion = UnityVersion::new(2022, 3, 62, UnityVersionType::Tuanjie, 8);

const EAC_MODIFIERS: [[i32; 8]; 16] = [
    [-3, -6, -9, -15, 2, 5, 8, 14],
    [-3, -7, -10, -13, 2, 6, 9, 12],
    [-2, -5, -8, -13, 1, 4, 7, 12],
    [-2, -4, -6, -13, 1, 3, 5, 12],
    [-3, -6, -8, -12, 2, 5, 7, 11],
    [-3, -7, -9, -11, 2, 6, 8, 10],
    [-4, -7, -8, -11, 3, 6, 7, 10],
    [-3, -5, -8, -11, 2, 4, 7, 10],
    [-2, -6, -8, -10, 1, 5, 7, 9],
    [-2, -5, -8, -10, 1, 4, 7, 9],
    [-2, -4, -8, -10, 1, 3, 7, 9],
    [-2, -5, -7, -10, 1, 4, 6, 9],
    [-3, -4, -7, -10, 2, 3, 6, 9],
    [-1, -2, -3, -10, 0, 1, 2, 9],
    [-4, -6, -8, -9, 3, 5, 7, 8],
    [-3, -5, -7, -9, 2, 4, 6, 8],
];

const EAC_TEXEL_ORDER: [usize; 16] = [15, 11, 7, 3, 14, 10, 6, 2, 13, 9, 5, 1, 12, 8, 4, 0];

pub fn is_unity_bundle(data: &[u8]) -> bool {
    [b"UnityFS\0".as_slice(), b"UnityWeb\0", b"UnityRaw\0"].iter().any(|signature| data.starts_with(signature))
}

pub fn is_unity_container(data: &[u8]) -> bool {
    is_unity_bundle(data) || crate::container::is_web_file(data)
}

pub fn decompress_texture(width: usize, height: usize, format: i32, image_data: &[u8], version: &crate::unity_version::UnityVersion, flip_y: bool) -> Option<Vec<u8>> {
    std::panic::catch_unwind(|| decode_texture(width, height, format, image_data, version, flip_y)).ok().flatten()
}

fn expand_rgb565(color: u16) -> [u32; 3] {
    let (r, g, b) = ((color >> 11) as u32 & 0x1F, (color >> 5) as u32 & 0x3F, color as u32 & 0x1F);
    [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]
}

fn restore_four_color_blocks(data: &[u8], stride: usize, pixels: &mut [u32]) {
    let columns = (stride / 4).max(1);
    for (index, block) in data.chunks_exact(16).enumerate() {
        let c0 = u16::from_le_bytes([block[8], block[9]]);
        let c1 = u16::from_le_bytes([block[10], block[11]]);
        if c0 > c1 {
            continue;
        }
        let (a, b) = (expand_rgb565(c0), expand_rgb565(c1));
        let palette = [a, b, std::array::from_fn(|i| (2 * a[i] + b[i]) / 3), std::array::from_fn(|i| (a[i] + 2 * b[i]) / 3)];
        let selectors = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);
        for texel in 0..16 {
            let at = (index / columns * 4 + texel / 4) * stride + index % columns * 4 + texel % 4;
            let Some(pixel) = pixels.get_mut(at) else { continue };
            let [r, g, b] = palette[(selectors >> (texel * 2)) as usize & 3];
            *pixel = (*pixel & 0xFF000000) | (r << 16) | (g << 8) | b;
        }
    }
}

fn restore_atc_middle_colors(data: &[u8], stride: usize, block_size: usize, pixels: &mut [u32]) {
    let columns = (stride / 4).max(1);
    let expand = |value: u32, bits: u32| {
        let shifted = value << (8 - bits);
        shifted | (shifted >> bits)
    };
    for (index, block) in data.chunks_exact(block_size).enumerate() {
        let color = &block[block_size - 8..];
        let c0 = u16::from_le_bytes([color[0], color[1]]) as u32;
        let c1 = u16::from_le_bytes([color[2], color[3]]) as u32;
        if c0 & 0x8000 == 0 {
            continue;
        }
        let high = [expand(c0 & 0x1F, 5), expand((c0 >> 5) & 0x1F, 5), expand((c0 >> 10) & 0x1F, 5)];
        let low = [expand(c1 & 0x1F, 5), expand((c1 >> 5) & 0x3F, 6), expand((c1 >> 11) & 0x1F, 5)];
        let middle: [u32; 3] = std::array::from_fn(|i| high[i].saturating_sub(low[i] / 4));
        let selectors = u32::from_le_bytes([color[4], color[5], color[6], color[7]]);
        for texel in 0..16 {
            if (selectors >> (texel * 2)) & 3 != 1 {
                continue;
            }
            let at = (index / columns * 4 + texel / 4) * stride + index % columns * 4 + texel % 4;
            if let Some(pixel) = pixels.get_mut(at) {
                *pixel = (*pixel & 0xFF000000) | (middle[2] << 16) | (middle[1] << 8) | middle[0];
            }
        }
    }
}

fn decode_eac_channel(block: &[u8], signed: bool) -> [u32; 16] {
    let multiplier = match (block[1] >> 1) & 0x78 {
        0 => 1,
        value => value as i32,
    };
    let modifiers = EAC_MODIFIERS[(block[1] & 0xF) as usize];
    let base = if signed { block[0] as i8 as i32 * 8 + 1023 } else { block[0] as i32 * 8 + 4 };
    let mut bits = u64::from_be_bytes([block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7]]);
    let mut channel = [0; 16];
    for texel in EAC_TEXEL_ORDER {
        channel[texel] = ((base + multiplier * modifiers[bits as usize & 7]).clamp(0, 2047) >> 3) as u32;
        bits >>= 3;
    }
    channel
}

fn decode_eac(data: &[u8], width: usize, height: usize, two_channels: bool, signed: bool, pixels: &mut [u32]) -> bool {
    let block_size = if two_channels { 16 } else { 8 };
    let columns = (width / 4).max(1);
    let blocks = columns * (height / 4);
    if data.len() < blocks * block_size {
        return false;
    }
    for (index, block) in data.chunks_exact(block_size).take(blocks).enumerate() {
        let red = decode_eac_channel(&block[..8], signed);
        let green = if two_channels { decode_eac_channel(&block[8..], signed) } else { [0; 16] };
        for texel in 0..16 {
            let at = (index / columns * 4 + texel / 4) * width + index % columns * 4 + texel % 4;
            if let Some(pixel) = pixels.get_mut(at) {
                *pixel = 0xFF000000 | (red[texel] << 16) | (green[texel] << 8);
            }
        }
    }
    true
}

fn decode_bc7(data: &[u8], width: usize, height: usize, pixels: &mut [u32]) -> bool {
    let blocks_w = width / 4;
    let blocks = blocks_w * (height / 4);
    if data.len() < blocks * 16 || pixels.len() < width * height {
        return false;
    }
    let mut block = [0u8; 64];
    for (i, compressed) in data.chunks_exact(16).take(blocks).enumerate() {
        bcdec_rs::bc7(compressed, &mut block, 16);
        let (bx, by) = (i % blocks_w * 4, i / blocks_w * 4);
        for (k, px) in block.chunks_exact(4).enumerate() {
            pixels[(by + k / 4) * width + bx + k % 4] = u32::from_le_bytes([px[2], px[1], px[0], px[3]]);
        }
    }
    true
}

pub fn decode_bc6h(data: &[u8], width: usize, height: usize, pixels: &mut [u32], signed: bool) -> bool {
    let blocks_w = width / 4;
    let blocks = blocks_w * (height / 4);
    if data.len() < blocks * 16 || pixels.len() < width * height {
        return false;
    }
    let to_u8 = |v: f32| (v * 255.0).clamp(0.0, 255.0) as u8;
    let mut block = [0f32; 48];
    for (i, compressed) in data.chunks_exact(16).take(blocks).enumerate() {
        bcdec_rs::bc6h_float(compressed, &mut block, 12, signed);
        let (bx, by) = (i % blocks_w * 4, i / blocks_w * 4);
        for (k, px) in block.chunks_exact(3).enumerate() {
            pixels[(by + k / 4) * width + bx + k % 4] = u32::from_le_bytes([to_u8(px[2]), to_u8(px[1]), to_u8(px[0]), 255]);
        }
    }
    true
}

pub(crate) fn minimum_input_size(format: i32, width: usize, height: usize) -> Option<usize> {
    let pixels = |bytes: usize| width.saturating_mul(height).saturating_mul(bytes);
    let blocks = |block_width: usize, block_height: usize, bytes: usize| width.div_ceil(block_width).saturating_mul(height.div_ceil(block_height)).saturating_mul(bytes);
    Some(match format {
        28 | 29 | 64 | 65 => 1,
        1 | 63 | 75 => pixels(1),
        2 | 7 | 9 | 13 | 15 | 21 | 62 | 76 | 79 => pixels(2),
        3 | 8 | 77 => pixels(3),
        4 | 5 | 14 | 16 | 18 | 22 | 37 | 72 | 78 | 80 => pixels(4),
        73 | 81 => pixels(6),
        17 | 19 | 74 | 82 => pixels(8),
        23 => pixels(12),
        6 | 20 => pixels(16),
        10 | 26 | 34 | 35 | 41 | 42 | 45 | 46 | 60 => blocks(4, 4, 8),
        11 | 12 | 24 | 25 | 27 | 36 | 43 | 44 | 47 | 48 | 54 | 61 | 66 => blocks(4, 4, 16),
        30 | 31 => width.max(16).saturating_mul(height.max(8)) / 4,
        32 | 33 => width.max(8).saturating_mul(height.max(8)) / 2,
        49 | 55 | 67 => blocks(5, 5, 16),
        50 | 56 | 68 => blocks(6, 6, 16),
        51 | 57 | 69 => blocks(8, 8, 16),
        52 | 58 | 70 => blocks(10, 10, 16),
        53 | 59 | 71 => blocks(12, 12, 16),
        _ => return None,
    })
}

pub(crate) fn block_dimensions(format: i32) -> (usize, usize) {
    match format {
        10 | 11 | 12 | 24 | 25 | 26 | 27 | 34 | 35 | 36 | 41 | 42 | 43 | 44 | 45 | 46 | 47 | 60 | 61 => (4, 4),
        30 | 31 => (8, 4),
        32 | 33 => (4, 4),
        48 | 54 | 66 => (4, 4),
        49 | 55 | 67 => (5, 5),
        50 | 56 | 68 => (6, 6),
        51 | 57 | 69 => (8, 8),
        52 | 58 | 70 => (10, 10),
        53 | 59 | 71 => (12, 12),
        _ => (1, 1),
    }
}

fn decode_image_file(width: usize, height: usize, format: i32, data: &[u8], flip_y: bool) -> Option<Vec<u8>> {
    let kind = match format {
        75..=77 => image::ImageFormat::Png,
        78 | 79 => image::ImageFormat::WebP,
        _ => return None,
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(data), kind);
    let mut limits = image::Limits::default();
    limits.max_image_width = u32::try_from(width).ok();
    limits.max_image_height = u32::try_from(height).ok();
    reader.limits(limits);
    let mut pixels = reader.decode().ok()?.into_rgba8();
    if pixels.dimensions() != (width as u32, height as u32) {
        return None;
    }
    if flip_y {
        image::imageops::flip_vertical_in_place(&mut pixels);
    }
    Some(pixels.into_raw())
}

fn has_swapped_bytes(platform: i32, format: i32, data: &[u8]) -> bool {
    match format {
        2 | 7 => BIG_ENDIAN_PLATFORMS.contains(&platform),
        10 | 12 => platform == XBOX360_PLATFORM,
        28 | 29 => platform == XBOX360_PLATFORM && data.starts_with(b"xH"),
        _ => false,
    }
}

fn decode_texture(width: usize, height: usize, format: i32, image_data: &[u8], version: &crate::unity_version::UnityVersion, flip_y: bool) -> Option<Vec<u8>> {
    width.checked_mul(height)?;
    if format >= 75 && version.ver_type() == UnityVersionType::Tuanjie && *version >= TUANJIE_IMAGE_FORMATS {
        return decode_image_file(width, height, format, image_data, flip_y);
    }
    if image_data.len() < minimum_input_size(format, width, height)? {
        return None;
    }
    let (block_w, block_h) = block_dimensions(format);
    let aligned_w = ((width + block_w - 1) / block_w) * block_w;
    let aligned_h = ((height + block_h - 1) / block_h) * block_h;
    let aligned_size = aligned_w.saturating_mul(aligned_h);
    let is_crunch = matches!(format, 28 | 29 | 64 | 65);
    let buffer_size = if is_crunch {
        width.saturating_mul(height).saturating_mul(2)
    } else {
        std::cmp::max(width.saturating_mul(height), aligned_size)
    };
    let mut decompressed = Vec::new();
    decompressed.try_reserve_exact(buffer_size).ok()?;
    decompressed.resize(buffer_size, 0u32);
    let mut success = false;
    let expected_input_size = match format {
        10 | 34 | 45 | 46 | 60 => {
            Some(((width + 3) / 4) * ((height + 3) / 4) * 8)
        }
        12 | 25 | 27 | 47 | 61 => {
            Some(((width + 3) / 4) * ((height + 3) / 4) * 16)
        }
        26 => {
            Some(((width + 3) / 4) * ((height + 3) / 4) * 8)
        }
        48 | 54 | 66 => {
            Some(((width + 3) / 4) * ((height + 3) / 4) * 16)
        }
        49 | 55 | 67 => {
            Some(((width + 4) / 5) * ((height + 4) / 5) * 16)
        }
        50 | 56 | 68 => {
            Some(((width + 5) / 6) * ((height + 5) / 6) * 16)
        }
        51 | 57 | 69 => {
            Some(((width + 7) / 8) * ((height + 7) / 8) * 16)
        }
        52 | 58 | 70 => {
            Some(((width + 9) / 10) * ((height + 9) / 10) * 16)
        }
        53 | 59 | 71 => {
            Some(((width + 11) / 12) * ((height + 11) / 12) * 16)
        }
        _ => None,
    };
    let safe_image_data = match expected_input_size {
        Some(size) if image_data.len() >= size => &image_data[0..size],
        _ => image_data,
    };
    match format {
        28 | 29 if version.major() != 0 && *version < (2017, 3) => {
            success = texture2ddecoder::decode_crunch(image_data, width, height, &mut decompressed).is_ok();
        }
        28 | 29 | 64 | 65 => {
            success = texture2ddecoder::decode_unity_crunch(image_data, width, height, &mut decompressed).is_ok();
        }
        1 => {
            for (i, &a) in safe_image_data.iter().enumerate().take(width * height) {
                decompressed[i] = (a as u32) << 24;
            }
            success = true;
        }
        2 => {
            for (i, chunk) in safe_image_data.chunks_exact(2).enumerate().take(width * height) {
                let val = u16::from_le_bytes([chunk[0], chunk[1]]);
                let a = ((val >> 12) & 0xF) as u8 * 17;
                let r = ((val >> 8) & 0xF) as u8 * 17;
                let g = ((val >> 4) & 0xF) as u8 * 17;
                let b = (val & 0xF) as u8 * 17;
                decompressed[i] = u32::from_le_bytes([b, g, r, a]);
            }
            success = true;
        }
        3 => {
            for (i, chunk) in safe_image_data.chunks_exact(3).enumerate().take(width * height) {
                decompressed[i] = u32::from_le_bytes([chunk[2], chunk[1], chunk[0], 255]);
            }
            success = true;
        }
        4 => {
            for (i, chunk) in safe_image_data.chunks_exact(4).enumerate().take(width * height) {
                decompressed[i] = u32::from_le_bytes([chunk[2], chunk[1], chunk[0], chunk[3]]);
            }
            success = true;
        }
        5 => {
            for (i, chunk) in safe_image_data.chunks_exact(4).enumerate().take(width * height) {
                decompressed[i] = u32::from_le_bytes([chunk[3], chunk[2], chunk[1], chunk[0]]);
            }
            success = true;
        }
        7 => {
            for (i, chunk) in safe_image_data.chunks_exact(2).enumerate().take(width * height) {
                let val = u16::from_le_bytes([chunk[0], chunk[1]]);
                let r = ((val >> 11) & 0x1F) as u8;
                let g = ((val >> 5) & 0x3F) as u8;
                let b = (val & 0x1F) as u8;
                let r8 = (r as u32 * 255 / 31) as u8;
                let g8 = (g as u32 * 255 / 63) as u8;
                let b8 = (b as u32 * 255 / 31) as u8;
                decompressed[i] = u32::from_le_bytes([b8, g8, r8, 255]);
            }
            success = true;
        }
        8 => {
            for (i, chunk) in safe_image_data.chunks_exact(3).enumerate().take(width * height) {
                decompressed[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 255]);
            }
            success = true;
        }
        10 => {
            success = texture2ddecoder::decode_bc1a(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        11 => {
            let bw = (width + 3) / 4;
            let bh = (height + 3) / 4;
            if safe_image_data.len() >= bw * bh * 16 {
                for by in 0..bh {
                    for bx in 0..bw {
                        let offset = (by * bw + bx) * 16;
                        let alpha = &safe_image_data[offset..offset + 8];
                        let color = &safe_image_data[offset + 8..offset + 16];
                        let mut block = [0u32; 16];
                        if texture2ddecoder::decode_bc1(color, 4, 4, &mut block).is_ok() {
                            for i in 0..16 {
                                let px = bx * 4 + (i % 4);
                                let py = by * 4 + (i / 4);
                                if px < width && py < height {
                                    let a = (alpha[i / 2] >> ((i % 2) * 4)) & 0xF;
                                    let a8 = a | (a << 4);
                                    let c = block[i].to_le_bytes();
                                    decompressed[py * aligned_w + px] = u32::from_le_bytes([c[0], c[1], c[2], a8]);
                                }
                            }
                        }
                    }
                }
                success = true;
            }
        }
        12 => {
            success = texture2ddecoder::decode_bc3(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        6 | 17 | 20 => {
            let bytes_per_channel = if format == 17 { 2 } else { 4 };
            let to_u8 = |c: &[u8]| -> u8 {
                let f = if bytes_per_channel == 2 {
                    crate::classes::mesh::f16_to_f32(u16::from_le_bytes([c[0], c[1]]))
                } else {
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]])
                };
                (f.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            };
            for (i, px) in safe_image_data.chunks_exact(bytes_per_channel * 4).enumerate().take(width * height) {
                let r = to_u8(&px[0..bytes_per_channel]);
                let g = to_u8(&px[bytes_per_channel..bytes_per_channel * 2]);
                let b = to_u8(&px[bytes_per_channel * 2..bytes_per_channel * 3]);
                let a = to_u8(&px[bytes_per_channel * 3..bytes_per_channel * 4]);
                decompressed[i] = u32::from_le_bytes(if format == 6 { [r, g, b, a] } else { [b, g, r, a] });
            }
            success = true;
        }
        13 => {
            for (i, chunk) in safe_image_data.chunks_exact(2).enumerate().take(width * height) {
                let val = u16::from_le_bytes([chunk[0], chunk[1]]);
                let r = ((val >> 12) & 0xF) as u8 * 17;
                let g = ((val >> 8) & 0xF) as u8 * 17;
                let b = ((val >> 4) & 0xF) as u8 * 17;
                let a = (val & 0xF) as u8 * 17;
                decompressed[i] = u32::from_le_bytes([b, g, r, a]);
            }
            success = true;
        }
        21 => {
            let yuv = |y: u8, u: u8, v: u8| -> [u8; 3] {
                let (c, d, e) = (y as i32 - 16, u as i32 - 128, v as i32 - 128);
                let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
                [clamp(298 * c + 409 * e), clamp(298 * c - 100 * d - 208 * e), clamp(298 * c + 516 * d)]
            };
            for (i, px) in safe_image_data.chunks_exact(4).enumerate() {
                for (k, y) in [px[0], px[2]].into_iter().enumerate() {
                    let at = i * 2 + k;
                    if at < width * height {
                        let [r, g, b] = yuv(y, px[1], px[3]);
                        decompressed[at] = u32::from_le_bytes([b, g, r, 255]);
                    }
                }
            }
            success = true;
        }
        22 => {
            for (i, px) in safe_image_data.chunks_exact(4).enumerate().take(width * height) {
                let n = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let scale = 2f32.powi((n >> 27) as i32 - 24);
                let to_u8 = |m: u32| (((m & 0x1FF) as f32 * scale).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                decompressed[i] = u32::from_le_bytes([to_u8(n >> 18), to_u8(n >> 9), to_u8(n), 255]);
            }
            success = true;
        }
        9 | 15 | 16 | 18 | 19 | 23 | 62 | 63 | 72 | 73 | 74 | 75..=82 => {
            let (channels, channel_size) = match format {
                9 => (1, 2),
                15 => (1, 2),
                16 => (2, 2),
                18 => (1, 4),
                19 => (2, 4),
                23 => (3, 4),
                62 => (2, 1),
                63 => (1, 1),
                72 => (2, 2),
                73 => (3, 2),
                74 => (4, 2),
                75 => (1, 1),
                76 => (2, 1),
                77 => (3, 1),
                78 => (4, 1),
                79 => (1, 2),
                80 => (2, 2),
                81 => (3, 2),
                _ => (4, 2),
            };
            let is_float = matches!(format, 15 | 16 | 18 | 19 | 23);
            let sign_bit = if format >= 75 { 0x80 } else { 0 };
            let to_u8 = |c: &[u8]| -> u8 {
                match (is_float, channel_size) {
                    (true, 2) => (crate::classes::mesh::f16_to_f32(u16::from_le_bytes([c[0], c[1]])).clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                    (true, _) => (f32::from_le_bytes([c[0], c[1], c[2], c[3]]).clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                    (false, _) => c[channel_size - 1] ^ sign_bit,
                }
            };
            for (i, px) in safe_image_data.chunks_exact(channels * channel_size).enumerate().take(width * height) {
                let mut rgba = [0u8, 0, 0, 255];
                for c in 0..channels {
                    rgba[c] = to_u8(&px[c * channel_size..(c + 1) * channel_size]);
                }
                decompressed[i] = u32::from_le_bytes([rgba[2], rgba[1], rgba[0], rgba[3]]);
            }
            success = true;
        }
        14 | 37 => {
            for (i, chunk) in safe_image_data.chunks_exact(4).enumerate().take(width * height) {
                decompressed[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
            success = true;
        }
        24 => {
            success = decode_bc6h(safe_image_data, aligned_w, aligned_h, &mut decompressed, false);
        }
        25 => {
            success = decode_bc7(safe_image_data, aligned_w, aligned_h, &mut decompressed);
        }
        26 => {
            success = texture2ddecoder::decode_bc4(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
            for pixel in &mut decompressed {
                *pixel = 0xFF000000 | (((*pixel >> 16) & 0xFF) * 0x010101);
            }
        }
        27 => {
            success = texture2ddecoder::decode_bc5(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        30 | 31 => {
            success = texture2ddecoder::decode_pvrtc_2bpp(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        32 | 33 => {
            success = texture2ddecoder::decode_pvrtc_4bpp(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        34 | 60 => {
            success = texture2ddecoder::decode_etc1(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        35 => {
            success = texture2ddecoder::decode_atc_rgb4(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        36 => {
            success = texture2ddecoder::decode_atc_rgba8(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        41 => {
            success = decode_eac(safe_image_data, aligned_w, aligned_h, false, false, &mut decompressed);
        }
        42 => {
            success = decode_eac(safe_image_data, aligned_w, aligned_h, false, true, &mut decompressed);
        }
        43 => {
            success = decode_eac(safe_image_data, aligned_w, aligned_h, true, false, &mut decompressed);
        }
        44 => {
            success = decode_eac(safe_image_data, aligned_w, aligned_h, true, true, &mut decompressed);
        }
        45 => {
            success = texture2ddecoder::decode_etc2_rgb(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        46 => {
            success = texture2ddecoder::decode_etc2_rgba1(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        47 | 61 => {
            success = texture2ddecoder::decode_etc2_rgba8(safe_image_data, aligned_w, aligned_h, &mut decompressed).is_ok();
        }
        48 | 54 | 66 => {
            success = texture2ddecoder::decode_astc(safe_image_data, aligned_w, aligned_h, 4, 4, &mut decompressed).is_ok();
        }
        49 | 55 | 67 => {
            success = texture2ddecoder::decode_astc(safe_image_data, aligned_w, aligned_h, 5, 5, &mut decompressed).is_ok();
        }
        50 | 56 | 68 => {
            success = texture2ddecoder::decode_astc(safe_image_data, aligned_w, aligned_h, 6, 6, &mut decompressed).is_ok();
        }
        51 | 57 | 69 => {
            success = texture2ddecoder::decode_astc(safe_image_data, aligned_w, aligned_h, 8, 8, &mut decompressed).is_ok();
        }
        52 | 58 | 70 => {
            success = texture2ddecoder::decode_astc(safe_image_data, aligned_w, aligned_h, 10, 10, &mut decompressed).is_ok();
        }
        53 | 59 | 71 => {
            success = texture2ddecoder::decode_astc(safe_image_data, aligned_w, aligned_h, 12, 12, &mut decompressed).is_ok();
        }
        _ => {}
    }
    if success && matches!(format, 11 | 12) {
        restore_four_color_blocks(safe_image_data, aligned_w, &mut decompressed);
    }
    if success && matches!(format, 35 | 36) {
        restore_atc_middle_colors(safe_image_data, aligned_w, if format == 35 { 8 } else { 16 }, &mut decompressed);
    }
    if success {
        let mut bytes = Vec::with_capacity(width * height * 4);
        for row in 0..height {
            let y = if flip_y { height - 1 - row } else { row };
            for x in 0..width {
                let idx = y * aligned_w + x;
                let p = decompressed[idx];
                let b = p.to_le_bytes();
                bytes.push(b[2]);
                bytes.push(b[1]);
                bytes.push(b[0]);
                bytes.push(b[3]);
            }
        }
        Some(bytes)
    } else {
        None
    }
}

pub fn decompress_unity_texture(value: &UnityValue, image_data: &[u8], version: &crate::unity_version::UnityVersion, platform: i32, flip_y: bool) -> Option<Vec<u8>> {
    let field = |key: &str| value.get(key).and_then(|v| v.as_i32()).unwrap_or(0);
    let (width, height) = (usize::try_from(field("m_Width")).ok()?, usize::try_from(field("m_Height")).ok()?);
    let format = field("m_TextureFormat");
    let swapped: Vec<u8>;
    let image_data = if has_swapped_bytes(platform, format, image_data) {
        swapped = image_data.chunks(2).flat_map(|pair| pair.iter().rev().copied()).collect();
        &swapped
    } else {
        image_data
    };
    let (format, image_data) = crate::swizzle::linear_texture(value, image_data, platform, format, width, height)?;
    decompress_texture(width, height, format, &image_data, version, flip_y)
}

pub fn sanitized_base_name(name: &str) -> String {
    let base_name = Path::new(name).file_name().map_or_else(|| name.to_string(), |f| f.to_string_lossy().to_string());
    base_name.replace(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.', "")
}

pub fn texture_file_name(name: &str) -> Option<String> {
    let base = sanitized_base_name(name);
    if base.is_empty() {
        None
    } else if base.ends_with(".png") {
        Some(base)
    } else {
        Some(format!("{}.png", base))
    }
}

#[derive(Default)]
struct ExtractedFiles {
    claimed: HashSet<String>,
    files: Vec<PathBuf>,
}

impl ExtractedFiles {
    fn write(&mut self, dir: &Path, name: &str, data: &[u8]) -> Option<PathBuf> {
        let mut dest = dir.join(name);
        let mut counter = 2;
        while !self.claimed.insert(dest.to_string_lossy().to_lowercase()) {
            if fs::read(&dest).is_ok_and(|existing| existing == data) {
                return Some(dest);
            }
            dest = dir.join(common::numbered_name(name, counter));
            counter += 1;
        }
        fs::write(&dest, data).ok()?;
        self.files.push(dest.clone());
        Some(dest)
    }
    fn reserve(&mut self, dir: &Path, names: &[String]) -> bool {
        let keys: Vec<String> = names.iter().map(|name| dir.join(name).to_string_lossy().to_lowercase()).collect();
        if keys.iter().collect::<HashSet<_>>().len() != keys.len() || keys.iter().any(|key| self.claimed.contains(key)) {
            return false;
        }
        self.claimed.extend(keys);
        true
    }
    fn write_reserved(&mut self, dir: &Path, name: &str, data: &[u8]) -> Option<PathBuf> {
        let dest = dir.join(name);
        fs::write(&dest, data).ok()?;
        self.files.push(dest.clone());
        Some(dest)
    }
    fn write_named(&mut self, dir: &Path, reserved: Option<&String>, name: &str, data: &[u8]) -> Option<PathBuf> {
        match reserved {
            Some(reserved) => self.write_reserved(dir, reserved, data),
            None => self.write(dir, name, data),
        }
    }
}

const EXTRACTED_CLASSES: [i32; 5] = [28, 49, 114, 329, 152];

type ObjectKey = (String, i64);

const SPINE_BLEND_MODES: [(&str, &str); 3] = [("additiveMaterials", "additive"), ("multiplyMaterials", "multiply"), ("screenMaterials", "screen")];

struct SpineBlendTextures {
    skeleton: ObjectKey,
    pages: Vec<(&'static str, String, ObjectKey)>,
}

fn resolve_key(asset_manager: &AssetManager, asset_name: &str, pptr: &UnityValue) -> Option<(String, ObjectKey)> {
    let UnityValue::PPtr { file_id, path_id } = pptr else { return None };
    let (file, obj) = asset_manager.resolve_pptr(asset_name, *file_id, *path_id)?;
    Some((file.to_string(), (file.to_string(), obj.path_id)))
}

fn material_textures(asset_manager: &AssetManager, asset_name: &str, material: &UnityValue) -> Vec<(String, ObjectKey)> {
    let Some((material_file, (_, material_id))) = resolve_key(asset_manager, asset_name, material) else { return Vec::new() };
    let Ok(material) = asset_manager.read_object_value(&material_file, 0, material_id) else { return Vec::new() };
    tex_env_textures(&material)
        .into_iter()
        .filter_map(|(property, texture)| Some((property, resolve_key(asset_manager, &material_file, texture)?.1)))
        .collect()
}

fn material_main_texture(asset_manager: &AssetManager, asset_name: &str, material: &UnityValue) -> Option<ObjectKey> {
    material_textures(asset_manager, asset_name, material).into_iter().find_map(|(property, key)| (property == "_MainTex").then_some(key))
}

struct SpineAtlasSpec {
    text: ObjectKey,
    pages: Vec<(ObjectKey, Vec<ObjectKey>)>,
}

fn spine_atlas_spec(value: &UnityValue, asset_manager: &AssetManager, asset_name: &str) -> Option<SpineAtlasSpec> {
    let (Some(atlas_file), Some(UnityValue::Array(materials))) = (value.get("atlasFile"), value.get("materials")) else { return None };
    let (_, text) = resolve_key(asset_manager, asset_name, atlas_file)?;
    let pages = materials
        .iter()
        .filter_map(|material| {
            let textures = material_textures(asset_manager, asset_name, material);
            let main = textures.iter().find_map(|(property, key)| (property == "_MainTex").then(|| key.clone()))?;
            let others = textures.into_iter().map(|(_, key)| key).filter(|key| *key != main).collect();
            Some((main, others))
        })
        .collect();
    Some(SpineAtlasSpec { text, pages })
}

fn spine_skeleton_spec(value: &UnityValue, asset_manager: &AssetManager, asset_name: &str) -> Option<(ObjectKey, Vec<ObjectKey>)> {
    let Some(UnityValue::Array(atlases)) = value.get("atlasAssets") else { return None };
    let (_, skeleton) = resolve_key(asset_manager, asset_name, value.get("skeletonJSON")?)?;
    Some((skeleton, atlases.iter().filter_map(|atlas| resolve_key(asset_manager, asset_name, atlas).map(|(_, key)| key)).collect()))
}

fn texture_name(asset_manager: &AssetManager, key: &ObjectKey) -> Option<String> {
    let value = asset_manager.read_object_skipping(&key.0, 0, key.1, &["image data"]).ok()?;
    value.get("m_Name").and_then(|n| n.as_str()).and_then(texture_file_name)
}

fn spine_numbered_name(name: &str, counter: usize) -> String {
    if counter < 2 { name.to_string() } else { common::numbered_name(name, counter) }
}

fn spine_mask_name(page: &str, mask: &str, counter: usize) -> String {
    let page_stem = page.strip_suffix(".png").unwrap_or(page);
    match mask.strip_prefix(page_stem) {
        Some(rest) if counter >= 2 && !rest.is_empty() => format!("{}{}", spine_numbered_name(page_stem, counter), rest),
        _ => spine_numbered_name(mask, counter),
    }
}

fn spine_atlas_name(skeleton: &str, atlas: &str) -> Option<String> {
    let lower = skeleton.to_ascii_lowercase();
    let stem = &skeleton[..[".skel", ".json"].iter().filter_map(|ext| lower.rfind(ext)).max()?];
    let ext = &atlas[atlas.to_ascii_lowercase().rfind(".atlas")?..];
    (!stem.is_empty()).then(|| format!("{stem}{ext}"))
}

fn rename_atlas_pages(text: &str, renames: &HashMap<String, String>) -> String {
    let mut expect_page = true;
    text.split_inclusive('\n')
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                expect_page = true;
                return line.to_string();
            }
            let is_page = std::mem::replace(&mut expect_page, false);
            if !is_page {
                return line.to_string();
            }
            let sanitized = sanitized_base_name(trimmed);
            match renames.get(trimmed).or_else(|| renames.get(&sanitized)) {
                Some(renamed) => line.replacen(trimmed, renamed, 1),
                None if !sanitized.is_empty() && sanitized != trimmed => line.replacen(trimmed, &sanitized, 1),
                None => line.to_string(),
            }
        })
        .collect()
}

#[derive(Default)]
struct SpineNames {
    files: HashMap<ObjectKey, String>,
    atlas_pages: HashMap<ObjectKey, HashMap<String, String>>,
    skeleton_pages: HashMap<ObjectKey, HashMap<String, String>>,
    copies: HashMap<ObjectKey, Vec<String>>,
}

const MAX_SPINE_COUNTER: usize = 64;

fn reserve_spine_names(
    asset_manager: &AssetManager,
    skeletons: &[(ObjectKey, Vec<ObjectKey>)],
    atlases: &HashMap<ObjectKey, SpineAtlasSpec>,
    text_names: &HashMap<ObjectKey, String>,
    extracted: &mut ExtractedFiles,
    dir: &Path,
) -> SpineNames {
    let mut names = SpineNames::default();
    let mut texture_names = HashMap::new();
    let mut texture_name_of = |key: &ObjectKey| texture_names.entry(key.clone()).or_insert_with(|| texture_name(asset_manager, key)).clone();
    for (skeleton, atlas_keys) in skeletons {
        let mut files: Vec<(ObjectKey, String)> = text_names.get(skeleton).map(|name| (skeleton.clone(), name.clone())).into_iter().collect();
        let mut pages = Vec::new();
        let mut masks = Vec::new();
        let specs: Vec<&SpineAtlasSpec> = atlas_keys.iter().filter_map(|key| atlases.get(key)).collect();
        let skeleton_name = text_names.get(skeleton).filter(|_| specs.len() == 1);
        for spec in specs {
            files.extend(text_names.get(&spec.text).map(|name| {
                let name = skeleton_name.and_then(|skel| spine_atlas_name(skel, name)).unwrap_or_else(|| name.clone());
                (spec.text.clone(), name)
            }));
            for (main, others) in &spec.pages {
                let Some(page) = texture_name_of(main) else { continue };
                for other in others {
                    masks.extend(texture_name_of(other).map(|mask| (other.clone(), page.clone(), mask)));
                }
                pages.push((spec.text.clone(), main.clone(), page));
            }
        }
        let is_new = |key: &ObjectKey| !names.files.contains_key(key);
        let copies: Vec<(ObjectKey, String)> = if skeleton_name.is_some() && is_new(skeleton) {
            files.iter().filter(|(key, _)| key != skeleton && !is_new(key)).cloned().collect()
        } else {
            Vec::new()
        };
        files.retain(|(key, _)| is_new(key));
        pages.retain(|(_, key, _)| is_new(key));
        masks.retain(|(key, _, _)| is_new(key));
        let mut seen = HashSet::new();
        files.retain(|(key, _)| seen.insert(key.clone()));
        pages.retain(|(_, key, _)| seen.insert(key.clone()));
        masks.retain(|(key, _, _)| seen.insert(key.clone()));
        let candidates = |counter: usize| -> Vec<(ObjectKey, String)> {
            files
                .iter()
                .map(|(key, name)| (key.clone(), spine_numbered_name(name, counter)))
                .chain(pages.iter().map(|(_, key, page)| (key.clone(), spine_numbered_name(page, counter))))
                .chain(masks.iter().map(|(key, page, mask)| (key.clone(), spine_mask_name(page, mask, counter))))
                .chain(copies.iter().map(|(key, name)| (key.clone(), spine_numbered_name(name, counter))))
                .collect()
        };
        let Some((counter, chosen)) = (1..=MAX_SPINE_COUNTER).map(|counter| (counter, candidates(counter))).find(|(_, chosen)| {
            let file_names: Vec<String> = chosen.iter().map(|(_, name)| name.clone()).collect();
            extracted.reserve(dir, &file_names)
        }) else {
            continue;
        };
        let mut chosen = chosen;
        for (atlas, name) in chosen.split_off(chosen.len() - copies.len()) {
            if let Some(renames) = names.atlas_pages.get(&atlas).cloned() {
                names.skeleton_pages.entry(skeleton.clone()).or_default().extend(renames);
            }
            names.copies.entry(atlas).or_default().push(name);
        }
        names.files.extend(chosen);
        if counter < 2 {
            continue;
        }
        for (atlas, _, page) in &pages {
            let renamed = spine_numbered_name(page, counter);
            names.atlas_pages.entry(atlas.clone()).or_default().insert(page.clone(), renamed.clone());
            names.skeleton_pages.entry(skeleton.clone()).or_default().insert(page.clone(), renamed);
        }
    }
    names
}

struct SpineVariant {
    skeleton: ObjectKey,
    pages: Vec<(ObjectKey, ObjectKey, Vec<ObjectKey>)>,
}

fn spine_variant_spec(value: &UnityValue, asset_manager: &AssetManager, asset_name: &str) -> Option<SpineVariant> {
    let overrides = material_overrides(value);
    if overrides.is_empty() {
        return None;
    }
    let (renderer_file, (_, renderer_id)) = resolve_key(asset_manager, asset_name, value.get("skeletonRenderer")?)?;
    let renderer = asset_manager.read_object_value(&renderer_file, 0, renderer_id).ok()?;
    let (data_file, (_, data_id)) = resolve_key(asset_manager, &renderer_file, renderer.get("skeletonDataAsset")?)?;
    let data = asset_manager.read_object_value(&data_file, 0, data_id).ok()?;
    let (_, skeleton) = resolve_key(asset_manager, &data_file, data.get("skeletonJSON")?)?;
    let pages: Vec<_> = overrides
        .into_iter()
        .filter_map(|(original, replacement)| {
            let original = material_main_texture(asset_manager, asset_name, original)?;
            let textures = material_textures(asset_manager, asset_name, replacement);
            let main = textures.iter().find_map(|(property, key)| (property == "_MainTex").then(|| key.clone()))?;
            let others = textures.into_iter().map(|(_, key)| key).filter(|key| *key != main).collect();
            (main != original).then_some((original, main, others))
        })
        .collect();
    (!pages.is_empty()).then_some(SpineVariant { skeleton, pages })
}

fn write_spine_variant(
    variant: &SpineVariant,
    asset_manager: &AssetManager,
    skeletons: &[(ObjectKey, Vec<ObjectKey>)],
    atlases: &HashMap<ObjectKey, SpineAtlasSpec>,
    written: &HashMap<ObjectKey, PathBuf>,
    extracted: &mut ExtractedFiles,
    dir: &Path,
) -> Option<()> {
    let file_name = |key: &ObjectKey| written.get(key).and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string());
    let skeleton_path = written.get(&variant.skeleton)?;
    let skeleton_file = file_name(&variant.skeleton)?;
    let atlas_keys: Vec<&ObjectKey> = skeletons.iter().filter(|(key, _)| *key == variant.skeleton).flat_map(|(_, atlases)| atlases).collect();
    let [atlas_key] = atlas_keys.as_slice() else { return None };
    let atlas_text = &atlases.get(*atlas_key)?.text;
    let atlas_path = written.get(atlas_text)?;
    let mut renames = HashMap::new();
    let mut masks = Vec::new();
    let mut name = None;
    for (original, replacement, others) in &variant.pages {
        let (Some(page), Some(page_replacement)) = (file_name(original), file_name(replacement)) else { continue };
        if name.is_none() {
            name = texture_name(asset_manager, original)
                .zip(texture_name(asset_manager, replacement))
                .and_then(|(o, r)| variant_skeleton_name(&skeleton_file, &o, &r));
        }
        masks.extend(others.iter().filter_map(|other| Some((page.clone(), page_replacement.clone(), written.get(other)?.clone()))));
        renames.insert(page, page_replacement);
    }
    let name = name?;
    let atlas_name = spine_atlas_name(&name, &file_name(atlas_text)?)?;
    let atlas = rename_atlas_pages(&fs::read_to_string(atlas_path).ok()?, &renames);
    let skeleton_data = fs::read(skeleton_path).ok()?;
    if !extracted.reserve(dir, &[name.clone(), atlas_name.clone()]) {
        return None;
    }
    extracted.write_reserved(dir, &name, &skeleton_data)?;
    extracted.write_reserved(dir, &atlas_name, atlas.as_bytes())?;
    for (page, page_replacement, mask_path) in masks {
        let mask = mask_path.file_name()?.to_string_lossy().to_string();
        let Some(target) = variant_mask_name(&page, &page_replacement, &mask).filter(|target| !target.eq_ignore_ascii_case(&mask)) else { continue };
        if let Ok(data) = fs::read(&mask_path) {
            extracted.write(dir, &target, &data);
        }
    }
    Some(())
}

fn spine_blend_textures(value: &UnityValue, asset_manager: &AssetManager, asset_name: &str) -> Option<SpineBlendTextures> {
    let blend = value.get("blendModeMaterials")?;
    let (_, skeleton) = resolve_key(asset_manager, asset_name, value.get("skeletonJSON")?)?;
    let pages: Vec<_> = SPINE_BLEND_MODES
        .iter()
        .flat_map(|(field, mode)| match blend.get(field) {
            Some(UnityValue::Array(entries)) => entries.iter().map(move |entry| (*mode, entry)).collect(),
            _ => Vec::new(),
        })
        .filter_map(|(mode, entry)| {
            let page = entry.get("pageName")?.as_str().filter(|p| !p.is_empty())?.to_string();
            Some((mode, page, material_main_texture(asset_manager, asset_name, entry.get("material")?)?))
        })
        .collect();
    (!pages.is_empty()).then_some(SpineBlendTextures { skeleton, pages })
}

fn spine_blend_json(spec: &SpineBlendTextures, written: &HashMap<ObjectKey, PathBuf>, renames: Option<&HashMap<String, String>>) -> Option<(String, Vec<u8>)> {
    let skeleton = written.get(&spec.skeleton)?.file_stem()?.to_string_lossy().to_string();
    let mut modes = serde_json::Map::new();
    for (mode, page, texture) in &spec.pages {
        let page = renames.and_then(|r| r.get(page)).unwrap_or(page);
        let Some(file) = written.get(texture).and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()) else { continue };
        if file.eq_ignore_ascii_case(page) {
            continue;
        }
        let pages = modes.entry(mode.to_string()).or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        pages.as_object_mut()?.insert(page.to_string(), serde_json::Value::String(file));
    }
    if modes.is_empty() {
        return None;
    }
    Some((format!("{}.blendtex", skeleton), serde_json::to_vec_pretty(&modes).ok()?))
}

fn unnamed_moc_stem(texts: &[(ObjectKey, String, Vec<u8>)]) -> String {
    let stems: Vec<&str> = texts.iter().filter_map(|(_, name, _)| name.strip_suffix(".model3.json")).collect();
    match stems.as_slice() {
        [stem] => stem.to_string(),
        _ => "model".to_string(),
    }
}

fn extract_assets_internal(asset_manager: AssetManager, out_dir: &Path, wanted: Option<&HashSet<(String, i64)>>, on_progress: &mut dyn FnMut(usize, usize)) -> Result<Vec<PathBuf>, String> {
    let is_wanted = |asset_name: &String, obj: &crate::objectreader::ObjectReader| {
        !matches!(obj.class_id, 28 | 74 | 114) || wanted.is_none_or(|w| w.contains(&(asset_name.clone(), obj.path_id)))
    };
    let mut extracted = ExtractedFiles::default();
    let mut pose_parts = Vec::new();
    let mut moc_stem = None;
    let mut clips = Vec::new();
    let mut textures = Vec::new();
    let mut page_textures = HashSet::new();
    let mut blend_specs = Vec::new();
    let mut atlas_specs = HashMap::new();
    let mut skeleton_specs = Vec::new();
    let mut variant_specs = Vec::new();
    let mut texts = Vec::new();
    let mut unnamed_mocs = Vec::new();
    let mut written = HashMap::new();
    let total = asset_manager
        .files
        .values()
        .flat_map(|sf| &sf.objects)
        .filter(|obj| obj.class_id == 74 || EXTRACTED_CLASSES.contains(&obj.class_id))
        .count();
    let mut done = 0;
    for (asset_name, sf) in &asset_manager.files {
        for obj in sf.objects.iter().filter(|obj| is_wanted(asset_name, obj)) {
            crate::pressure::check_disk()?;
            let class_id = obj.class_id;
            if class_id == 74 {
                clips.push((asset_name.as_str(), obj.path_id));
                continue;
            }
            if !EXTRACTED_CLASSES.contains(&class_id) {
                continue;
            }
            if class_id == 28 {
                textures.push((asset_name.as_str(), sf, obj.path_id));
                continue;
            }
            on_progress(done, total);
            done += 1;
            let value = match asset_manager.read_object_value(asset_name, 0, obj.path_id) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if class_id == 114 {
                variant_specs.extend(spine_variant_spec(&value, &asset_manager, asset_name));
            }
            let name = match value.get("m_Name") {
                Some(UnityValue::String(s)) if !s.is_empty() => s.clone(),
                _ => {
                    if class_id == 114 && let Some((moc, _)) = common::monobehaviour_content(&value, &asset_manager, asset_name, obj).filter(|(data, _)| data.starts_with(b"MOC3")) {
                        unnamed_mocs.push(moc);
                    }
                    continue;
                }
            };
            let sanitized_base = sanitized_base_name(&name);
            if sanitized_base.is_empty() {
                continue;
            }
            if class_id == 114 && common::resolve_class_name(&value, &asset_manager, asset_name).as_deref() == Some("CubismPosePart") {
                pose_parts.extend(common::pose_part(&value, &asset_manager, asset_name));
                continue;
            }
            if class_id == 114 {
                if let Some(spec) = spine_atlas_spec(&value, &asset_manager, asset_name) {
                    page_textures.extend(spec.pages.iter().map(|(main, _)| main.clone()));
                    atlas_specs.insert((asset_name.clone(), obj.path_id), spec);
                }
                skeleton_specs.extend(spine_skeleton_spec(&value, &asset_manager, asset_name));
                blend_specs.extend(spine_blend_textures(&value, &asset_manager, asset_name));
            }
            if class_id == 49 || class_id == 114 {
                let content = if class_id == 49 {
                    match value.get("m_Script") {
                        Some(UnityValue::String(s)) => Some((s.as_bytes().to_vec(), common::ContentKind::Other)),
                        Some(UnityValue::Bytes(b)) => Some((b.clone(), common::ContentKind::Other)),
                        _ => None,
                    }
                } else {
                    let mut blobs = Vec::new();
                    common::criware_blobs(&value, "", &mut blobs);
                    if !blobs.is_empty() {
                        let cri_dir = out_dir.join("CriWare");
                        let _ = std::fs::create_dir_all(&cri_dir);
                        for (key, ext, data) in blobs {
                            extracted.write(&cri_dir, &common::criware_filename(&sanitized_base, &key, ext), &data);
                        }
                    }
                    common::monobehaviour_content(&value, &asset_manager, asset_name, obj)
                };
                if let Some((data, kind)) = content {
                    let final_name = common::content_filename(&sanitized_base, &data, kind);
                    let final_data = common::finalize_content(&final_name, data);
                    if class_id == 49 {
                        texts.push(((asset_name.clone(), obj.path_id), final_name, final_data));
                        continue;
                    }
                    let Some(dest) = extracted.write(out_dir, &final_name, &final_data) else { continue };
                    if final_name.ends_with(".moc3") {
                        moc_stem = Some(common::moc_stem(&sanitized_base));
                    }
                    written.insert((asset_name.clone(), obj.path_id), dest);
                }
            } else if class_id == 329 || class_id == 152 {
                let video_data = crate::classes::videoclip::video_bytes(&value, &asset_manager);
                if !video_data.is_empty() {
                    let dot_ext = format!(".{}", crate::classes::videoclip::extension(&video_data, &value));
                    let final_name = if sanitized_base.ends_with(&dot_ext) {
                        sanitized_base.clone()
                    } else {
                        format!("{}{}", sanitized_base, dot_ext)
                    };
                    extracted.write(out_dir, &final_name, &video_data);
                }
            }
        }
    }
    for moc in unnamed_mocs {
        let stem = unnamed_moc_stem(&texts);
        extracted.write(out_dir, &format!("{}.moc3", stem), &moc);
        moc_stem = Some(stem);
    }
    let text_names = texts.iter().map(|(key, name, _)| (key.clone(), name.clone())).collect();
    let spine_names = reserve_spine_names(&asset_manager, &skeleton_specs, &atlas_specs, &text_names, &mut extracted, out_dir);
    let atlas_texts: HashSet<ObjectKey> = atlas_specs.values().map(|spec| spec.text.clone()).collect();
    let no_renames = HashMap::new();
    for (key, final_name, final_data) in texts {
        let renames = spine_names.atlas_pages.get(&key).or_else(|| atlas_texts.contains(&key).then_some(&no_renames));
        let final_data = match renames.and_then(|r| std::str::from_utf8(&final_data).ok().map(|text| rename_atlas_pages(text, r))) {
            Some(text) => text.into_bytes(),
            None => final_data,
        };
        for copy in spine_names.copies.get(&key).into_iter().flatten() {
            extracted.write_reserved(out_dir, copy, &final_data);
        }
        let Some(dest) = extracted.write_named(out_dir, spine_names.files.get(&key), &final_name, &final_data) else { continue };
        if final_name.ends_with(".moc3") {
            moc_stem = Some(common::moc_stem(&final_name));
        }
        written.insert(key, dest);
    }
    textures.sort_by_key(|(asset_name, _, path_id)| !page_textures.contains(&(asset_name.to_string(), *path_id)));
    for (asset_name, sf, path_id) in textures {
        crate::pressure::check_disk()?;
        on_progress(done, total);
        done += 1;
        let Ok(value) = asset_manager.read_object_value(asset_name, 0, path_id) else { continue };
        let Some(final_name) = value.get("m_Name").and_then(|n| n.as_str()).and_then(texture_file_name) else { continue };
        let dimension = |key: &str| value.get(key).map_or(0, |v| i32::try_from_unity_value(v).unwrap_or(0) as usize);
        let (width, height) = (dimension("m_Width"), dimension("m_Height"));
        if width == 0 || height == 0 {
            continue;
        }
        let image_data = common::texture_image(&value, &asset_manager);
        if image_data.is_empty() {
            continue;
        }
        if let Some(rgba_data) = decompress_unity_texture(&value, &image_data, &sf.unity_version, sf.target_platform, true) {
            if let Ok(png) = encode_png(&rgba_data, width as u32, height as u32) {
                let key = (asset_name.to_string(), path_id);
                written.extend(extracted.write_named(out_dir, spine_names.files.get(&key), &final_name, &png).map(|dest| (key, dest)));
            }
        }
    }
    for variant in &variant_specs {
        write_spine_variant(variant, &asset_manager, &skeleton_specs, &atlas_specs, &written, &mut extracted, out_dir);
    }
    for spec in &blend_specs {
        if let Some((name, json)) = spine_blend_json(spec, &written, spine_names.skeleton_pages.get(&spec.skeleton)) {
            extracted.write(out_dir, &name, &json);
        }
    }
    if moc_stem.is_some() {
        let mut targets = HashMap::new();
        for (asset_name, path_id) in clips {
            on_progress(done, total);
            done += 1;
            let Ok(clip) = asset_manager.read_object_value(asset_name, 0, path_id) else { continue };
            let Some(name) = clip.get("m_Name").and_then(|n| n.as_str()).map(sanitized_base_name).filter(|n| !n.is_empty()) else { continue };
            let file_name = format!("{}.motion3.json", name);
            if extracted.claimed.contains(&out_dir.join(&file_name).to_string_lossy().to_lowercase()) {
                continue;
            }
            let names = targets.entry(asset_name).or_insert_with(|| crate::cubism_clip::target_names(&asset_manager, asset_name));
            if let Some(json) = crate::cubism_clip::motion3_json(&clip, names, &asset_manager, asset_name) {
                extracted.write(out_dir, &file_name, &json);
            }
        }
    }
    on_progress(total, total);
    if !pose_parts.is_empty() {
        let name = format!("{}.pose3.json", moc_stem.unwrap_or_else(|| "model".to_string()));
        if let Some(serialized) = common::pose_json(pose_parts) {
            extracted.write(out_dir, &name, &serialized);
        }
    }
    Ok(extracted.files)
}

fn encode_png(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(data).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn is_unity_file(data: &[u8]) -> bool {
    is_unity_container(data) || crate::metadata::looks_like_serialized_file(data) || crate::metadata::looks_like_old_serialized_file(data, data.len() as u64)
}

pub fn extract_unity_assets<P: AsRef<Path>>(bundle_bytes: &[u8], out_dir: P) -> Result<Vec<PathBuf>, String> {
    let out_dir = out_dir.as_ref();
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    extract_unity_assets_with_resources(bundle_bytes, "data.assets", Vec::new(), out_dir)
}

pub fn extract_unity_assets_with_resources<P: AsRef<Path>>(data: &[u8], name: &str, resources: Vec<(String, Vec<u8>)>, out_dir: P) -> Result<Vec<PathBuf>, String> {
    let out_dir = out_dir.as_ref();
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut asset_manager = AssetManager::from_bytes(data.to_vec(), name).map_err(|e| format!("Failed to read file: {}", e))?;
    for (resource_name, resource_data) in resources {
        let resource_name = resource_name.rsplit(['/', '\\']).next().unwrap_or(&resource_name).to_string();
        asset_manager.add_raw_file(resource_name, resource_data);
    }
    extract_assets_internal(asset_manager, out_dir, None, &mut |_, _| {})
}

pub fn extract_unity_assets_from_path<P: AsRef<Path>, Q: AsRef<Path>>(bundle_path: P, out_dir: Q) -> Result<Vec<PathBuf>, String> {
    extract_unity_assets_from_path_with_progress(bundle_path, out_dir, None, &mut |_, _| {})
}

pub fn extract_unity_assets_from_path_with_progress<P: AsRef<Path>, Q: AsRef<Path>>(
    bundle_path: P,
    out_dir: Q,
    wanted: Option<&HashSet<(String, i64)>>,
    on_progress: &mut dyn FnMut(usize, usize),
) -> Result<Vec<PathBuf>, String> {
    let out_dir = out_dir.as_ref();
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let asset_manager = AssetManager::open_path(bundle_path).map_err(|e| format!("Failed to read file: {}", e))?;
    extract_assets_internal(asset_manager, out_dir, wanted, on_progress)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_only_page_lines() {
        let renames = HashMap::from([("a.png".to_string(), "a (2).png".to_string()), ("b.png".to_string(), "b (2).png".to_string())]);
        let v3 = "\r\na.png\r\nsize: 4,4\r\na.png\r\n  rotate: false\r\n\r\nb.png\r\nsize: 4,4\r\n";
        assert_eq!(rename_atlas_pages(v3, &renames), "\r\na (2).png\r\nsize: 4,4\r\na.png\r\n  rotate: false\r\n\r\nb (2).png\r\nsize: 4,4\r\n");
        let v4 = "a.png\nsize:4,4\nregion\nbounds:0,0,1,1\n\nc.png\nsize:4,4\n";
        assert_eq!(rename_atlas_pages(v4, &renames), "a (2).png\nsize:4,4\nregion\nbounds:0,0,1,1\n\nc.png\nsize:4,4\n");
    }

    #[test]
    fn sanitizes_page_lines_like_texture_files() {
        let renames = HashMap::from([("b_1.png".to_string(), "b_1 (2).png".to_string())]);
        let text = "\na_ 1.png\nsize: 4,4\na_ 1.png\n\nb_ 1.png\nsize: 4,4\n";
        assert_eq!(rename_atlas_pages(text, &renames), "\na_1.png\nsize: 4,4\na_ 1.png\n\nb_1 (2).png\nsize: 4,4\n");
    }

    #[test]
    fn skl_texts_are_named_by_their_content() {
        let name = |base: &str, data: &[u8]| common::content_filename(base, data, common::ContentKind::Other);
        assert_eq!(name("fox.skl", b"{\"skeleton\":{}}"), "fox.json");
        assert_eq!(name("fox.skl", &[0xff, 0x01]), "fox.skel");
        assert_eq!(name("fox.atlas", b"fox.png"), "fox.atlas");
    }

    #[test]
    fn mask_follows_numbered_page_stem() {
        assert_eq!(spine_mask_name("p.png", "p_alpha.png", 1), "p_alpha.png");
        assert_eq!(spine_mask_name("p.png", "p_alpha.png", 2), "p (2)_alpha.png");
        assert_eq!(spine_mask_name("p.png", "other.png", 3), "other (3).png");
        assert_eq!(spine_numbered_name("s.skel", 2), "s (2).skel");
        assert_eq!(spine_atlas_name("S_01.skel", "s01.atlas").as_deref(), Some("S_01.atlas"));
        assert_eq!(spine_atlas_name("S_01.skel.bytes", "s01.atlas.txt").as_deref(), Some("S_01.atlas.txt"));
        assert_eq!(spine_atlas_name("S.json", "a.atlas").as_deref(), Some("S.atlas"));
        assert_eq!(spine_atlas_name("S", "a.atlas"), None);
        assert_eq!(spine_atlas_name("S.skel", "a.txt"), None);
    }

    #[test]
    fn reserve_rejects_claimed_and_duplicate_names() {
        let dir = Path::new("out");
        let mut files = ExtractedFiles::default();
        assert!(files.reserve(dir, &["a.skel".to_string(), "a.atlas".to_string()]));
        assert!(!files.reserve(dir, &["A.atlas".to_string()]));
        assert!(!files.reserve(dir, &["x.png".to_string(), "X.png".to_string()]));
        assert!(files.reserve(dir, &["a (2).skel".to_string(), "a (2).atlas".to_string()]));
    }

    #[test]
    fn bc7_matches_texture2ddecoder() {
        let (w, h) = (12, 8);
        let mut state = 0x2545f4914f6cdd1du64;
        let data: Vec<u8> = (0..w * h).map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        }).collect();
        let mut expected = vec![0u32; w * h];
        texture2ddecoder::decode_bc7(&data, w, h, &mut expected).unwrap();
        let mut actual = vec![0u32; w * h];
        assert!(decode_bc7(&data, w, h, &mut actual));
        assert_eq!(actual, expected);
        assert!(!decode_bc7(&data[..data.len() - 1], w, h, &mut actual));
    }

    fn decode(format: i32, width: i32, height: i32, data: &[u8], platform: i32, version: &str, flip_y: bool) -> Option<Vec<u8>> {
        let fields = [("m_Width", width), ("m_Height", height), ("m_TextureFormat", format)];
        let value = UnityValue::Map(fields.map(|(k, v)| (k.to_string(), UnityValue::Int32(v))).into());
        decompress_unity_texture(&value, data, &version.parse().unwrap(), platform, flip_y)
    }

    #[test]
    fn sixteen_bit_colors_are_swapped_on_big_endian_platforms() {
        for platform in BIG_ENDIAN_PLATFORMS {
            assert_eq!(decode(7, 1, 1, &[0xF8, 0], platform, "5.0.0f1", false).unwrap(), [255, 0, 0, 255]);
            assert_eq!(decode(2, 1, 1, &[0xFF, 0], platform, "5.0.0f1", false).unwrap(), [255, 0, 0, 255]);
        }
        assert_eq!(decode(7, 1, 1, &[0, 0xF8], 19, "5.0.0f1", false).unwrap(), [255, 0, 0, 255]);
        assert_eq!(decode(2, 1, 1, &[0, 0xFF], 19, "5.0.0f1", false).unwrap(), [255, 0, 0, 255]);
    }

    #[test]
    fn crunched_data_is_swapped_only_when_its_signature_is() {
        assert!(has_swapped_bytes(XBOX360_PLATFORM, 28, b"xH"));
        assert!(!has_swapped_bytes(XBOX360_PLATFORM, 28, b"Hx"));
        assert!(!has_swapped_bytes(19, 29, b"xH"));
    }

    #[test]
    fn etc_rgba8_3ds_has_sixteen_byte_blocks() {
        let data: Vec<u8> = (0..4u8).flat_map(|i| [60 * i, 0x11, 0, 0, 0, 0, 0, 0, 0x40 * i, 0x20 * i, 0x10, 0, 0, 0, 0, 0]).collect();
        let pixels = decode(61, 8, 8, &data, 13, "5.0.0f1", false).unwrap();
        assert_eq!(pixels, decode(47, 8, 8, &data, 13, "5.0.0f1", false).unwrap());
        assert!(decode(61, 8, 8, &data[..32], 13, "5.0.0f1", false).is_none());
    }

    #[test]
    fn decodes_rgb_float_and_old_bgra32() {
        let data: Vec<u8> = [1.0f32, 0.0, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(decode(23, 1, 1, &data, 19, "5.0.0f1", false).unwrap(), [255, 0, 255, 255]);
        assert_eq!(decode(37, 1, 1, &[1, 2, 3, 4], 19, "5.0.0f1", false).unwrap(), [3, 2, 1, 4]);
    }

    #[test]
    fn tuanjie_image_formats_are_png_and_webp_files() {
        let rows = [[10, 20, 30, 255], [40, 50, 60, 128]];
        let image = image::RgbaImage::from_raw(1, 2, rows.concat()).unwrap();
        for (format, kind) in [(75, image::ImageFormat::Png), (78, image::ImageFormat::WebP)] {
            let mut file = std::io::Cursor::new(Vec::new());
            image.write_to(&mut file, kind).unwrap();
            let file = file.into_inner();
            assert_eq!(decode(format, 1, 2, &file, 19, "2022.3.62t8", false).unwrap(), rows.concat());
            assert_eq!(decode(format, 1, 2, &file, 19, "2022.3.62t8", true).unwrap(), [rows[1], rows[0]].concat());
            assert!(decode(format, 2, 2, &file, 19, "2022.3.62t8", false).is_none());
        }
        assert_eq!(decode(75, 1, 1, &[0xFF], 19, "2022.3.62t7", false).unwrap(), [127, 0, 0, 255]);
        assert_eq!(decode(75, 1, 1, &[0xFF], 19, "2022.3.62f8", false).unwrap(), [127, 0, 0, 255]);
    }

    #[test]
    fn bc6h_mode15_uses_second_endpoint() {
        let mut block = [0xFFu8; 16];
        block[0] = 0xEF;
        let mut pixels = [0u32; 16];
        assert!(decode_bc6h(&block, 4, 4, &mut pixels, false));
        assert_eq!(pixels, [u32::MAX; 16]);
        assert!(!decode_bc6h(&block[..15], 4, 4, &mut pixels, false));
    }
}
