use crate::assets::AssetManager;
use crate::extractor::{decompress_unity_texture, minimum_input_size};
use crate::swizzle::SWITCH_PLATFORM;
use crate::unity_version::UnityVersion;
use crate::value::UnityValue;
use std::collections::BTreeMap;

pub const CUBEMAP: i32 = 89;
pub const TEXTURE_3D: i32 = 117;
pub const TEXTURE_2D_ARRAY: i32 = 187;
pub const CUBEMAP_ARRAY: i32 = 188;

const CUBE_FACES: usize = 6;
const CROSS: [(usize, usize); CUBE_FACES] = [(2, 1), (0, 1), (1, 0), (1, 2), (1, 1), (3, 1)];
const MAX_SIDE: usize = 16384;
const MAX_PIXELS: usize = 1 << 26;

pub struct Layers<T> {
    pub width: usize,
    pub height: usize,
    pub cube: bool,
    pub images: Vec<Vec<T>>,
}

pub struct Sheet<T> {
    pub width: usize,
    pub height: usize,
    pub shown: usize,
    pub pixels: Vec<T>,
}

impl<T: Copy + Default> Layers<T> {
    pub fn sheet(&self) -> Option<Sheet<T>> {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || self.images.is_empty() || self.images.iter().any(|i| i.len() != w * h * 4) {
            return None;
        }
        let cross = self.cube && self.images.len() == CUBE_FACES && w * 4 <= MAX_SIDE && h * 3 <= MAX_SIDE;
        let (columns, rows, shown) = if cross { (4, 3, CUBE_FACES) } else { self.grid() };
        let row = columns * w * 4;
        let mut pixels = vec![T::default(); row * rows * h];
        for (i, image) in self.images.iter().take(shown).enumerate() {
            let (x, y) = if cross { CROSS[i] } else { (i % columns, i / columns) };
            for (line, source) in image.chunks_exact(w * 4).enumerate() {
                let at = (y * h + line) * row + x * w * 4;
                pixels[at..at + w * 4].copy_from_slice(source);
            }
        }
        Some(Sheet { width: columns * w, height: rows * h, shown, pixels })
    }

    fn grid(&self) -> (usize, usize, usize) {
        let (max_columns, max_rows) = (MAX_SIDE / self.width, MAX_SIDE / self.height);
        let shown = self.images.len().min((MAX_PIXELS / (self.width * self.height)).max(1));
        let wanted = if self.cube { CUBE_FACES } else { (shown as f64).sqrt().ceil() as usize };
        let columns = wanted.clamp(1, max_columns).min(shown);
        let shown = shown.min(columns * max_rows);
        (columns, shown.div_ceil(columns), shown)
    }
}

pub fn is_layered(class_id: i32) -> bool {
    matches!(class_id, CUBEMAP | TEXTURE_3D | TEXTURE_2D_ARRAY | CUBEMAP_ARRAY)
}

pub fn texture_format(value: &UnityValue, version: &UnityVersion) -> Option<i32> {
    if let Some(format) = value.get("m_TextureFormat").and_then(UnityValue::as_i32) {
        return Some(format);
    }
    let format = value.get("m_Format").and_then(UnityValue::as_i32)?;
    if version.major() < 2019 { Some(format) } else { from_graphics_format(format) }
}

fn from_graphics_format(format: i32) -> Option<i32> {
    Some(match format {
        1 | 5 => 63,
        2 | 6 => 62,
        3 | 7 => 3,
        4 | 8 => 4,
        9 => 75,
        10 => 76,
        11 => 77,
        12 => 78,
        21 => 9,
        22 => 72,
        23 => 73,
        24 => 74,
        25 => 79,
        26 => 80,
        27 => 81,
        28 => 82,
        45 => 15,
        46 => 16,
        48 => 17,
        49 => 18,
        50 => 19,
        51 => 23,
        52 => 20,
        57 | 59 => 14,
        68 => 7,
        73 => 22,
        96 | 97 => 10,
        98 | 99 => 11,
        100 | 101 => 12,
        102 => 26,
        104 => 27,
        106 | 107 => 24,
        108 | 109 => 25,
        110 | 111 => 30,
        112 | 113 => 32,
        114 | 115 => 31,
        116 | 117 => 33,
        118 => 34,
        119 | 120 => 45,
        121 | 122 => 46,
        123 | 124 => 47,
        125 => 41,
        126 => 42,
        127 => 43,
        128 => 44,
        129..=140 => 48 + (format - 129) / 2,
        145..=150 => 66 + format - 145,
        _ => return None,
    })
}

fn decode_layers<T>(
    class_id: i32,
    value: &UnityValue,
    data: &[u8],
    version: &UnityVersion,
    platform: i32,
    decode: impl Fn(&UnityValue, &[u8], bool) -> Option<Vec<T>>,
) -> Option<Layers<T>> {
    let field = |key: &str| value.get(key).and_then(UnityValue::as_i32).and_then(|v| usize::try_from(v).ok()).filter(|v| *v > 0);
    let width = field("m_Width")?;
    let height = if class_id == CUBEMAP_ARRAY { width } else { field("m_Height")? };
    let format = texture_format(value, version)?;
    let count = match class_id {
        CUBEMAP => CUBE_FACES,
        CUBEMAP_ARRAY => field("m_CubemapCount")?.checked_mul(CUBE_FACES)?,
        _ => field("m_Depth")?,
    };
    let stride = match class_id {
        TEXTURE_3D if platform == SWITCH_PLATFORM => return None,
        TEXTURE_3D => minimum_input_size(format, width, height)?,
        CUBEMAP => field("m_CompleteImageSize").filter(|s| s.checked_mul(count).is_some_and(|all| all <= data.len())).unwrap_or(data.len() / count),
        _ => data.len() / count,
    };
    if stride == 0 || stride.checked_mul(count)? > data.len() {
        return None;
    }
    let mut layer = BTreeMap::from([("m_Width", width as i32), ("m_Height", height as i32), ("m_TextureFormat", format)].map(|(k, v)| (k.to_string(), UnityValue::Int32(v))));
    if let Some(blob) = value.get("m_PlatformBlob") {
        layer.insert("m_PlatformBlob".to_string(), blob.clone());
    }
    let layer = UnityValue::Map(layer);
    let cube = matches!(class_id, CUBEMAP | CUBEMAP_ARRAY);
    let images = data.chunks_exact(stride).take(count).map(|part| decode(&layer, part, !cube)).collect::<Option<Vec<_>>>()?;
    Some(Layers { width, height, cube, images })
}

pub fn read_layers(class_id: i32, value: &UnityValue, assets: &AssetManager, version: &UnityVersion, platform: i32) -> Option<Layers<u8>> {
    let data = crate::export_common::texture_image(value, assets);
    decode_layers(class_id, value, &data, version, platform, |layer, part, flip| decompress_unity_texture(layer, part, version, platform, flip))
}

pub fn read_hdr_layers(class_id: i32, value: &UnityValue, assets: &AssetManager, version: &UnityVersion, platform: i32) -> Option<Layers<f32>> {
    if !crate::hdr::is_hdr_format(texture_format(value, version)?) {
        return None;
    }
    let data = crate::export_common::texture_image(value, assets);
    decode_layers(class_id, value, &data, version, platform, |layer, part, flip| crate::hdr::decode_hdr_texture(layer, part, platform, flip).map(|(_, _, pixels)| pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(fields: &[(&str, i32)]) -> UnityValue {
        UnityValue::Map(fields.iter().map(|(k, v)| (k.to_string(), UnityValue::Int32(*v))).collect())
    }

    fn version(text: &str) -> UnityVersion {
        text.parse().unwrap()
    }

    fn decode(class_id: i32, value: &UnityValue, data: &[u8], unity: &str) -> Option<Layers<u8>> {
        let version = version(unity);
        decode_layers(class_id, value, data, &version, 13, |layer, part, flip| decompress_unity_texture(layer, part, &version, 13, flip))
    }

    fn reds(sheet: &Sheet<u8>) -> Vec<u8> {
        sheet.pixels.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn cubemap_faces_skip_mips_and_make_a_cross() {
        let cube = value(&[("m_Width", 1), ("m_Height", 1), ("m_TextureFormat", 4), ("m_CompleteImageSize", 8)]);
        let data: Vec<u8> = (1..=6).flat_map(|i| [i, 0, 0, 255, 99, 99, 99, 99]).collect();
        let sheet = decode(CUBEMAP, &cube, &data, "2022.3.10f1").unwrap().sheet().unwrap();
        assert_eq!((sheet.width, sheet.height, sheet.shown), (4, 3, 6));
        assert_eq!(reds(&sheet), [0, 3, 0, 0, 2, 5, 1, 6, 0, 4, 0, 0]);
    }

    #[test]
    fn array_layers_use_the_graphics_format_and_are_flipped() {
        let array = value(&[("m_Width", 1), ("m_Height", 2), ("m_Depth", 3), ("m_Format", 8)]);
        let data: Vec<u8> = (1..=6).flat_map(|i| [i, 0, 0, 255]).collect();
        let layers = decode(TEXTURE_2D_ARRAY, &array, &data, "2022.3.10f1").unwrap();
        assert_eq!(layers.images.len(), 3);
        let sheet = layers.sheet().unwrap();
        assert_eq!((sheet.width, sheet.height), (2, 4));
        assert_eq!(reds(&sheet), [2, 4, 1, 3, 6, 0, 5, 0]);
    }

    #[test]
    fn volume_slices_come_from_the_first_mip() {
        let volume = value(&[("m_Width", 1), ("m_Height", 1), ("m_Depth", 2), ("m_Format", 4)]);
        let data = [7, 0, 0, 255, 8, 0, 0, 255, 99, 99, 99, 99];
        assert_eq!(reds(&decode(TEXTURE_3D, &volume, &data, "2018.4.1f1").unwrap().sheet().unwrap()), [7, 8]);
        assert!(decode(TEXTURE_3D, &volume, &data[..4], "2018.4.1f1").is_none());
    }

    #[test]
    fn cubemap_arrays_put_one_cube_on_each_row() {
        let cubes = value(&[("m_Width", 1), ("m_CubemapCount", 2), ("m_Format", 8)]);
        let data: Vec<u8> = (1..=12).flat_map(|i| [i, 0, 0, 255]).collect();
        let sheet = decode(CUBEMAP_ARRAY, &cubes, &data, "2022.3.10f1").unwrap().sheet().unwrap();
        assert_eq!((sheet.width, sheet.height), (6, 2));
        assert_eq!(reds(&sheet), (1..=12).collect::<Vec<u8>>());
    }

    #[test]
    fn a_sheet_stops_at_the_size_limit() {
        let layers = Layers { width: 8192, height: 1, cube: false, images: vec![vec![0u8; 8192 * 4]; 9] };
        let sheet = layers.sheet().unwrap();
        assert_eq!((sheet.width, sheet.height, sheet.shown), (16384, 5, 9));
        let tall = Layers { width: 1, height: 16384, cube: false, images: vec![vec![0u8; 16384 * 4]; 9] };
        assert_eq!(tall.sheet().unwrap().shown, 3);
    }

    #[test]
    fn unknown_formats_are_refused() {
        assert_eq!(from_graphics_format(131), Some(49));
        assert_eq!(from_graphics_format(140), Some(53));
        assert_eq!(from_graphics_format(13), None);
    }
}
