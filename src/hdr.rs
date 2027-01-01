use crate::value::UnityValue;

pub fn is_hdr_format(format: i32) -> bool {
    matches!(format, 15..=20 | 22..=24)
}

pub fn texture_format(value: &UnityValue) -> i32 {
    value.get("m_TextureFormat").and_then(UnityValue::as_i32).unwrap_or(0)
}

pub fn texture_bytes(value: &UnityValue, asset_manager: &crate::assets::AssetManager) -> Vec<u8> {
    crate::export_common::texture_image(value, asset_manager)
}

pub fn decode_hdr_texture(value: &UnityValue, image_data: &[u8], platform: i32, flip_y: bool) -> Option<(usize, usize, Vec<f32>)> {
    let field = |key: &str| value.get(key).and_then(UnityValue::as_i32).unwrap_or(0);
    let (width, height) = (usize::try_from(field("m_Width")).ok()?, usize::try_from(field("m_Height")).ok()?);
    let format = field("m_TextureFormat");
    if width == 0 || height == 0 || !is_hdr_format(format) {
        return None;
    }
    let (format, image_data) = crate::swizzle::linear_texture(value, image_data, platform, format, width, height)?;
    let rgba = std::panic::catch_unwind(|| decode(width, height, format, &image_data)).ok().flatten()?;
    if !flip_y {
        return Some((width, height, rgba));
    }
    let row = width * 4;
    let flipped = (0..height).rev().flat_map(|y| rgba[y * row..(y + 1) * row].iter().copied()).collect();
    Some((width, height, flipped))
}

fn half(c: &[u8]) -> f32 {
    crate::classes::mesh::f16_to_f32(u16::from_le_bytes([c[0], c[1]]))
}

fn single(c: &[u8]) -> f32 {
    f32::from_le_bytes([c[0], c[1], c[2], c[3]])
}

fn decode(width: usize, height: usize, format: i32, data: &[u8]) -> Option<Vec<f32>> {
    let count = width.checked_mul(height)?;
    let out_len = count.checked_mul(4)?;
    let need = match format {
        15 => count.checked_mul(2)?,
        16 => count.checked_mul(4)?,
        17 => count.checked_mul(8)?,
        18 => count.checked_mul(4)?,
        19 => count.checked_mul(8)?,
        20 => count.checked_mul(16)?,
        23 => count.checked_mul(12)?,
        _ => 0,
    };
    if need > 0 && data.len() < need {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).ok()?;
    out.resize(out_len, 0.0);
    match format {
        15..=20 | 23 => {
            let (channels, size) = match format {
                15 => (1, 2),
                16 => (2, 2),
                17 => (4, 2),
                18 => (1, 4),
                19 => (2, 4),
                23 => (3, 4),
                _ => (4, 4),
            };
            if data.len() < count * channels * size {
                return None;
            }
            let read = if size == 2 { half } else { single };
            for (i, px) in data.chunks_exact(channels * size).take(count).enumerate() {
                let o = &mut out[i * 4..i * 4 + 4];
                o[3] = 1.0;
                for c in 0..channels {
                    o[c] = read(&px[c * size..(c + 1) * size]);
                }
            }
        }
        22 => {
            if data.len() < count * 4 {
                return None;
            }
            for (i, px) in data.chunks_exact(4).take(count).enumerate() {
                let n = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let scale = 2f32.powi((n >> 27) as i32 - 24);
                out[i * 4..i * 4 + 4].copy_from_slice(&[(n & 0x1FF) as f32 * scale, ((n >> 9) & 0x1FF) as f32 * scale, ((n >> 18) & 0x1FF) as f32 * scale, 1.0]);
            }
        }
        24 => {
            let blocks_w = width.div_ceil(4);
            let blocks = blocks_w * height.div_ceil(4);
            if data.len() < blocks * 16 {
                return None;
            }
            let mut block = [0f32; 48];
            for (i, compressed) in data.chunks_exact(16).take(blocks).enumerate() {
                bcdec_rs::bc6h_float(compressed, &mut block, 12, false);
                let (bx, by) = (i % blocks_w * 4, i / blocks_w * 4);
                for (k, px) in block.chunks_exact(3).enumerate() {
                    let (x, y) = (bx + k % 4, by + k / 4);
                    if x < width && y < height {
                        let at = (y * width + x) * 4;
                        out[at..at + 4].copy_from_slice(&[px[0], px[1], px[2], 1.0]);
                    }
                }
            }
        }
        _ => return None,
    }
    Some(out)
}

pub fn encode_exr(width: usize, height: usize, rgba: &[f32]) -> Result<Vec<u8>, String> {
    let image = image::Rgba32FImage::from_raw(width as u32, height as u32, rgba.to_vec()).ok_or("bad image size")?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba32F(image).write_to(&mut out, image::ImageFormat::OpenExr).map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn texture(format: i32, width: i32, height: i32) -> UnityValue {
        let mut m = BTreeMap::new();
        m.insert("m_Width".to_string(), UnityValue::Int32(width));
        m.insert("m_Height".to_string(), UnityValue::Int32(height));
        m.insert("m_TextureFormat".to_string(), UnityValue::Int32(format));
        UnityValue::Map(m)
    }

    #[test]
    fn decodes_half_values_above_one_and_flips_rows() {
        let to_half = |f: f32| half::f16::from_f32(f).to_bits().to_le_bytes();
        let data: Vec<u8> = [4.0f32, 0.5, 0.25, 1.0, 0.0, 0.0, 0.0, 1.0].iter().flat_map(|&f| to_half(f)).collect();
        let (w, h, rgba) = decode_hdr_texture(&texture(17, 1, 2), &data, 0, true).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(&rgba[..4], &[0.0, 0.0, 0.0, 1.0]);
        assert_eq!(&rgba[4..], &[4.0, 0.5, 0.25, 1.0]);
    }

    #[test]
    fn decodes_rgb9e5() {
        let n: u32 = (16 << 27) | (256 << 18) | (128 << 9) | 256;
        let (_, _, rgba) = decode_hdr_texture(&texture(22, 1, 1), &n.to_le_bytes(), 0, false).unwrap();
        assert_eq!(rgba, vec![256.0 / 256.0, 128.0 / 256.0, 256.0 / 256.0, 1.0]);
    }

    #[test]
    fn decodes_three_channel_floats() {
        let data: Vec<u8> = [4.0f32, 0.5, 0.25].iter().flat_map(|v| v.to_le_bytes()).collect();
        let (_, _, rgba) = decode_hdr_texture(&texture(23, 1, 1), &data, 0, false).unwrap();
        assert_eq!(rgba, [4.0, 0.5, 0.25, 1.0]);
    }

    #[test]
    fn ldr_formats_are_not_hdr() {
        assert!(decode_hdr_texture(&texture(4, 1, 1), &[0, 0, 0, 0], 0, false).is_none());
    }

    #[test]
    fn exr_round_trip_keeps_float_values() {
        let rgba = vec![8.0f32, 0.5, 0.0, 1.0];
        let exr = encode_exr(1, 1, &rgba).unwrap();
        let back = image::load_from_memory_with_format(&exr, image::ImageFormat::OpenExr).unwrap().into_rgba32f();
        assert_eq!(back.into_raw(), rgba);
    }
}
