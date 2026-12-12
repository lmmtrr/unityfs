use crate::extractor::sanitized_base_name;
use crate::value::UnityValue;

pub const CUSTOM_MATERIALS_FIELDS: [&str; 2] = ["customMaterialOverrides", "skeletonRenderer"];

const SKELETON_EXTS: [&str; 7] = [".skel.bytes", ".json.bytes", ".json.txt", ".skel", ".json", ".bytes", ".txt"];

fn is_set(value: &UnityValue) -> bool {
    match value {
        UnityValue::Boolean(b) => *b,
        other => other.as_i64().is_some_and(|n| n != 0),
    }
}

fn is_null_pptr(value: &UnityValue) -> bool {
    matches!(value, UnityValue::PPtr { path_id: 0, .. } | UnityValue::Null)
}

pub fn material_overrides(component: &UnityValue) -> Vec<(&UnityValue, &UnityValue)> {
    let Some(UnityValue::Array(items)) = component.get("customMaterialOverrides") else { return Vec::new() };
    items
        .iter()
        .filter(|item| !item.get("overrideDisabled").is_some_and(is_set))
        .filter_map(|item| Some((item.get("originalMaterial")?, item.get("replacementMaterial")?)))
        .filter(|(original, replacement)| !is_null_pptr(original) && !is_null_pptr(replacement))
        .collect()
}

pub fn tex_env_textures(material: &UnityValue) -> Vec<(String, &UnityValue)> {
    let Some(UnityValue::Array(tex_envs)) = material.get("m_SavedProperties").and_then(|p| p.get("m_TexEnvs")) else { return Vec::new() };
    tex_envs
        .iter()
        .filter_map(|entry| {
            let (key, env) = match entry {
                UnityValue::Map(m) => (m.get("first")?, m.get("second")?),
                UnityValue::Array(a) if a.len() == 2 => (&a[0], &a[1]),
                _ => return None,
            };
            let property = key.as_str().or_else(|| key.get("name")?.as_str())?.to_string();
            Some((property, env.get("m_Texture")?))
        })
        .collect()
}

pub fn main_texture(material: &UnityValue) -> Option<&UnityValue> {
    tex_env_textures(material).into_iter().find_map(|(property, texture)| (property == "_MainTex").then_some(texture))
}

fn texture_stem(name: &str) -> String {
    let base = sanitized_base_name(name);
    match base.len().checked_sub(4).filter(|&i| base.is_char_boundary(i) && base[i..].eq_ignore_ascii_case(".png")) {
        Some(i) => base[..i].to_string(),
        None => base,
    }
}

pub fn variant_skeleton_name(skeleton: &str, original_texture: &str, replacement_texture: &str) -> Option<String> {
    let (original, replacement) = (texture_stem(original_texture), texture_stem(replacement_texture));
    if replacement.is_empty() || replacement.eq_ignore_ascii_case(&original) {
        return None;
    }
    let suffix = match replacement.strip_prefix(original.as_str()) {
        Some(rest) if !original.is_empty() => rest.to_string(),
        _ => format!("_{replacement}"),
    };
    let lower = skeleton.to_ascii_lowercase();
    let ext_len = SKELETON_EXTS.iter().find(|ext| lower.ends_with(*ext)).map_or(0, |ext| ext.len());
    let (stem, ext) = skeleton.split_at(skeleton.len() - ext_len);
    (!stem.is_empty()).then(|| format!("{stem}{suffix}{ext}"))
}

pub fn variant_mask_name(page: &str, replacement: &str, mask: &str) -> Option<String> {
    let (page, replacement) = (texture_stem(page), texture_stem(replacement));
    let rest = mask.strip_prefix(page.as_str()).filter(|rest| !rest.is_empty() && !page.is_empty())?;
    Some(format!("{replacement}{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_name_uses_texture_suffix() {
        assert_eq!(variant_skeleton_name("A_03.skel", "A_032.png", "A_032_dmm.png").as_deref(), Some("A_03_dmm.skel"));
        assert_eq!(variant_skeleton_name("A_03", "A_032", "A_032_dmm").as_deref(), Some("A_03_dmm"));
        assert_eq!(variant_skeleton_name("A.skel.bytes", "p", "q").as_deref(), Some("A_q.skel.bytes"));
        assert_eq!(variant_skeleton_name("A.skel", "p.png", "p.png"), None);
    }

    #[test]
    fn mask_follows_replacement_page() {
        assert_eq!(variant_mask_name("A_032.png", "A_032_dmm.png", "A_032_alpha.png").as_deref(), Some("A_032_dmm_alpha.png"));
        assert_eq!(variant_mask_name("A_032.png", "B.png", "other.png"), None);
    }

    #[test]
    fn disabled_and_empty_overrides_are_skipped() {
        let pptr = |path_id| UnityValue::PPtr { file_id: 0, path_id };
        let item = |disabled: u8, original, replacement| {
            UnityValue::Map(
                [("overrideDisabled", UnityValue::UInt8(disabled)), ("originalMaterial", pptr(original)), ("replacementMaterial", pptr(replacement))]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            )
        };
        let component = UnityValue::Map([("customMaterialOverrides".to_string(), UnityValue::Array(vec![item(1, 1, 2), item(0, 3, 0), item(0, 5, 6)]))].into_iter().collect());
        let overrides = material_overrides(&component);
        assert_eq!(overrides.len(), 1);
        assert!(matches!(overrides[0].1, UnityValue::PPtr { path_id: 6, .. }));
    }
}
