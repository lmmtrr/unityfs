use crate::extractor::{block_dimensions, minimum_input_size};
use crate::value::UnityValue;
use std::borrow::Cow;

pub(crate) const SWITCH_PLATFORM: i32 = 38;

const GOB_WIDTH: usize = 64;
const GOB_HEIGHT: usize = 8;
const GOB_SIZE: usize = GOB_WIDTH * GOB_HEIGHT;
const SECTOR_WIDTH: usize = 16;
const MAX_BLOCK_HEIGHT_LOG2: u32 = 5;

pub(crate) fn linear_texture<'a>(value: &UnityValue, data: &'a [u8], platform: i32, format: i32, width: usize, height: usize) -> Option<(i32, Cow<'a, [u8]>)> {
    let blob = if platform == SWITCH_PLATFORM && !matches!(format, 28 | 29 | 64 | 65) { platform_blob(value) } else { Vec::new() };
    if blob.is_empty() {
        return Some((format, Cow::Borrowed(data)));
    }
    let block_height_log2 = u32::from_le_bytes(blob.get(8..12)?.try_into().ok()?);
    if block_height_log2 > MAX_BLOCK_HEIGHT_LOG2 {
        return None;
    }
    let format = match format {
        3 => 4,
        8 => 14,
        other => other,
    };
    if matches!(format, 30..=33) {
        return None;
    }
    let block_bytes = minimum_input_size(format, 1, 1).filter(|bytes| bytes.is_power_of_two())?;
    if data.len() < minimum_input_size(format, width, height)? {
        return None;
    }
    let (block_width, block_height) = block_dimensions(format);
    let row_bytes = width.div_ceil(block_width) * block_bytes;
    Some((format, Cow::Owned(deswizzle(data, row_bytes, height.div_ceil(block_height), 1 << block_height_log2)?)))
}

fn platform_blob(value: &UnityValue) -> Vec<u8> {
    match value.get("m_PlatformBlob") {
        Some(UnityValue::Bytes(bytes)) => bytes.clone(),
        Some(UnityValue::Array(items)) => items.iter().filter_map(|v| v.as_i64().map(|b| b as u8)).collect(),
        _ => Vec::new(),
    }
}

fn deswizzle(data: &[u8], row_bytes: usize, rows: usize, gobs_per_block: usize) -> Option<Vec<u8>> {
    let block_size = gobs_per_block * GOB_SIZE;
    let block_row_size = row_bytes.div_ceil(GOB_WIDTH) * block_size;
    let mut out = Vec::new();
    out.try_reserve_exact(row_bytes * rows).ok()?;
    for y in 0..rows {
        let gob = y / GOB_HEIGHT;
        let line = y % GOB_HEIGHT;
        let row_start = gob / gobs_per_block * block_row_size + gob % gobs_per_block * GOB_SIZE + line / 2 * 64 + line % 2 * 16;
        for x in (0..row_bytes).step_by(SECTOR_WIDTH) {
            let sector = x % GOB_WIDTH / SECTOR_WIDTH;
            let start = row_start + x / GOB_WIDTH * block_size + sector / 2 * 256 + sector % 2 * 32;
            out.extend_from_slice(data.get(start..start + SECTOR_WIDTH.min(row_bytes - x))?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{UnityVersion, decompress_unity_texture};

    fn texture(format: i32, width: usize, height: usize, blob: Vec<u8>) -> UnityValue {
        let fields = [("m_Width", width as i32), ("m_Height", height as i32), ("m_TextureFormat", format)];
        let mut map: std::collections::BTreeMap<_, _> = fields.map(|(k, v)| (k.to_string(), UnityValue::Int32(v))).into();
        map.insert("m_PlatformBlob".to_string(), UnityValue::Bytes(blob));
        UnityValue::Map(map)
    }

    fn blob(block_height_log2: u32) -> Vec<u8> {
        [[0; 8].as_slice(), &block_height_log2.to_le_bytes()].concat()
    }

    fn noise(len: usize) -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect()
    }

    fn swizzle(linear: &[u8], row_bytes: usize, gobs_per_block: usize) -> Vec<u8> {
        let rows = linear.len() / row_bytes;
        let gobs_x = row_bytes.div_ceil(64);
        let blocks_y = rows.div_ceil(8 * gobs_per_block);
        let mut out = vec![0xCD; gobs_x * blocks_y * gobs_per_block * 512];
        for (i, &byte) in linear.iter().enumerate() {
            let (x, y) = (i % row_bytes, i / row_bytes);
            let block = y / (8 * gobs_per_block) * gobs_x + x / 64;
            let gob = block * gobs_per_block + y / 8 % gobs_per_block;
            let inside = (x & 0x20) << 3 | (y & 6) << 5 | (x & 0x10) << 1 | (y & 1) << 4 | x & 0xF;
            out[gob * 512 + inside] = byte;
        }
        out
    }

    #[test]
    fn restores_every_block_height_and_element_size() {
        for (format, block, bytes) in [(1, 1, 1), (62, 1, 2), (4, 1, 4), (17, 1, 8), (20, 1, 16), (10, 4, 8), (47, 4, 16), (25, 4, 16), (50, 6, 16), (69, 8, 16)] {
            for log2 in 0..=5 {
                for (width, height) in [(1, 1), (37, 29), (130, 270)] {
                    let row_bytes = usize::div_ceil(width, block) * bytes;
                    let linear = noise(row_bytes * usize::div_ceil(height, block));
                    let data = swizzle(&linear, row_bytes, 1 << log2);
                    let (out_format, out) = linear_texture(&texture(format, width, height, blob(log2)), &data, SWITCH_PLATFORM, format, width, height).unwrap();
                    assert_eq!(out_format, format);
                    assert!(out == linear, "format {format} log2 {log2} size {width}x{height}");
                }
            }
        }
    }

    #[test]
    fn decodes_rgb24_as_rgba32_without_padding_and_flips() {
        let (width, height) = (5, 9);
        let linear = noise(width * height * 4);
        let data = swizzle(&linear, width * 4, 1);
        let value = texture(3, width, height, blob(0));
        let decode = |flip| decompress_unity_texture(&value, &data, &UnityVersion::default(), SWITCH_PLATFORM, flip).unwrap();
        assert_eq!(decode(false), linear);
        let flipped: Vec<u8> = linear.chunks(width * 4).rev().flatten().copied().collect();
        assert_eq!(decode(true), flipped);
    }

    #[test]
    fn decodes_hdr_textures() {
        let (width, height) = (3, 10);
        let pixels: Vec<f32> = (0..width * height * 4).map(|i| i as f32).collect();
        let linear: Vec<u8> = pixels.iter().flat_map(|v| v.to_le_bytes()).collect();
        let data = swizzle(&linear, width * 16, 2);
        let decoded = crate::hdr::decode_hdr_texture(&texture(20, width, height, blob(1)), &data, SWITCH_PLATFORM, false).unwrap();
        assert_eq!(decoded, (width, height, pixels));
    }

    #[test]
    fn other_platforms_empty_blobs_and_crunch_stay_linear() {
        let data = noise(64);
        for (platform, blob, format) in [(19, blob(1), 4), (SWITCH_PLATFORM, Vec::new(), 4), (SWITCH_PLATFORM, blob(1), 29)] {
            let (_, out) = linear_texture(&texture(format, 4, 4, blob), &data, platform, format, 4, 4).unwrap();
            assert!(matches!(out, Cow::Borrowed(_)));
            assert_eq!(&out[..], &data[..]);
        }
    }

    #[test]
    fn refuses_what_it_cannot_restore() {
        let read = |format, blob, data: &[u8], side| linear_texture(&texture(format, side, side, blob), data, SWITCH_PLATFORM, format, side, side).is_some();
        let data = noise(512);
        assert!(read(4, blob(0), &data, 8));
        assert!(!read(4, blob(0), &data, 9));
        assert!(!read(4, blob(6), &data, 8));
        assert!(!read(4, vec![0; 11], &data, 8));
        assert!(!read(33, blob(0), &data, 8));
        assert!(!read(77, blob(0), &data, 8));
        assert!(!read(20, blob(0), &data, i32::MAX as usize));
    }
}
