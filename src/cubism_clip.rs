use std::collections::{BTreeMap, HashMap};
use crate::assets::AssetManager;
use crate::value::UnityValue;

pub(crate) struct Key {
    pub(crate) time: f32,
    pub(crate) value: f32,
    pub(crate) in_slope: f32,
    pub(crate) out_slope: f32,
}

pub(crate) fn num(value: Option<&UnityValue>) -> Option<f32> {
    match value? {
        UnityValue::Float(f) => Some(*f),
        UnityValue::Double(d) => Some(*d as f32),
        UnityValue::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        other => other.as_i64().map(|v| v as f32),
    }
}

pub(crate) fn floats(value: Option<&UnityValue>) -> Vec<f32> {
    match value {
        Some(UnityValue::Array(items)) => items.iter().filter_map(|v| num(Some(v))).collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn words(value: Option<&UnityValue>) -> Vec<u32> {
    match value {
        Some(UnityValue::Array(items)) => items.iter().filter_map(|v| v.as_i64().map(|w| w as u32)).collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn target_names(asset_manager: &AssetManager, asset_name: &str) -> HashMap<u32, String> {
    let Some(sf) = asset_manager.files.get(asset_name) else { return HashMap::new() };
    let mut nodes: HashMap<i64, (String, i64)> = HashMap::new();
    for obj in sf.objects.iter().filter(|o| o.class_id == 4 || o.class_id == 224) {
        let Ok(transform) = asset_manager.read_object_value(asset_name, 0, obj.path_id) else { continue };
        let Some(UnityValue::PPtr { path_id: go_id, .. }) = transform.get("m_GameObject") else { continue };
        let father = match transform.get("m_Father") {
            Some(UnityValue::PPtr { path_id, .. }) => *path_id,
            _ => 0,
        };
        let Ok(go) = asset_manager.read_object_value(asset_name, 0, *go_id) else { continue };
        let Some(name) = go.get("m_Name").and_then(|n| n.as_str()) else { continue };
        nodes.insert(obj.path_id, (name.to_string(), father));
    }
    let mut targets = HashMap::new();
    for (name, father) in nodes.values() {
        let mut path = name.clone();
        targets.insert(crc32fast::hash(path.as_bytes()), name.clone());
        let mut current = *father;
        let mut depth = 0;
        while let Some((parent, next)) = nodes.get(&current).filter(|_| depth < 64) {
            path = format!("{}/{}", parent, path);
            targets.insert(crc32fast::hash(path.as_bytes()), name.clone());
            current = *next;
            depth += 1;
        }
    }
    targets
}

fn binding_target(binding: &UnityValue, asset_manager: &AssetManager, asset_name: &str) -> Option<&'static str> {
    if binding.get("typeID").and_then(|v| v.as_i32()) != Some(114) {
        return None;
    }
    let class_name = match binding.get("script") {
        Some(UnityValue::PPtr { file_id, path_id }) => asset_manager
            .read_object_value(asset_name, *file_id, *path_id)
            .ok()
            .and_then(|s| s.get("m_ClassName").and_then(|n| n.as_str()).map(str::to_string)),
        _ => None,
    };
    match class_name.as_deref() {
        Some("CubismParameter") => Some("Parameter"),
        Some("CubismPart") => Some("PartOpacity"),
        Some("CubismRenderController") => Some("Model"),
        Some(_) => None,
        None => {
            let attribute = binding.get("attribute").and_then(|v| v.as_i64())? as u32;
            if attribute == crc32fast::hash(b"Value") {
                Some("Parameter")
            } else if attribute == crc32fast::hash(b"Opacity") {
                Some("PartOpacity")
            } else {
                None
            }
        }
    }
}

fn binding_dimension(binding: &UnityValue) -> usize {
    if binding.get("typeID").and_then(|v| v.as_i32()) != Some(4) {
        return 1;
    }
    match binding.get("attribute").and_then(|v| v.as_i64()) {
        Some(2) => 4,
        _ => 3,
    }
}

pub(crate) fn streamed_keys(data: &[u32], curves: &mut BTreeMap<usize, Vec<Key>>) {
    let mut open: HashMap<usize, [f32; 4]> = HashMap::new();
    let mut i = 0;
    while i + 2 <= data.len() {
        let time = f32::from_bits(data[i]);
        let count = data[i + 1] as usize;
        i += 2;
        for _ in 0..count {
            if i + 5 > data.len() {
                return;
            }
            let index = data[i] as usize;
            let coeff = [f32::from_bits(data[i + 1]), f32::from_bits(data[i + 2]), f32::from_bits(data[i + 3]), f32::from_bits(data[i + 4])];
            i += 5;
            if !time.is_finite() {
                continue;
            }
            let keys = curves.entry(index).or_default();
            let mut in_slope = 0.0;
            if let (Some(prev), Some([a, b, c, d])) = (keys.last(), open.get(&index)) {
                let dt = time - prev.time;
                let reached = ((a * dt + b) * dt + c) * dt + d;
                in_slope = if (reached - coeff[3]).abs() > 1e-4 * (1.0 + coeff[3].abs()) { f32::INFINITY } else { (3.0 * a * dt + 2.0 * b) * dt + c };
            }
            keys.push(Key { time, value: coeff[3], in_slope, out_slope: coeff[2] });
            open.insert(index, coeff);
        }
    }
}

pub(crate) fn dense_keys(dense: &UnityValue, offset: usize, curves: &mut BTreeMap<usize, Vec<Key>>) {
    let count = num(dense.get("m_CurveCount")).unwrap_or(0.0) as usize;
    let frames = num(dense.get("m_FrameCount")).unwrap_or(0.0) as usize;
    let rate = num(dense.get("m_SampleRate")).filter(|r| *r > 0.0).unwrap_or(30.0);
    let begin = num(dense.get("m_BeginTime")).unwrap_or(0.0);
    let samples = floats(dense.get("m_SampleArray"));
    for curve in 0..count {
        let keys = curves.entry(offset + curve).or_default();
        for frame in 0..frames {
            let Some(&value) = samples.get(frame * count + curve) else { break };
            keys.push(Key { time: begin + frame as f32 / rate, value, in_slope: 0.0, out_slope: 0.0 });
        }
        for k in 1..keys.len() {
            let slope = (keys[k].value - keys[k - 1].value) / (keys[k].time - keys[k - 1].time);
            keys[k - 1].out_slope = slope;
            keys[k].in_slope = slope;
        }
    }
}

fn segments(keys: &[Key], duration: f32, points: &mut usize, segment_count: &mut usize) -> Vec<f32> {
    let mut out = vec![0.0, keys[0].value];
    *points += 1;
    if keys[0].time > 0.0 {
        out.extend([0.0, keys[0].time, keys[0].value]);
        *points += 1;
        *segment_count += 1;
    }
    for pair in keys.windows(2) {
        let (p, k) = (&pair[0], &pair[1]);
        let dt = k.time - p.time;
        if dt <= 0.0 {
            continue;
        }
        let linear = (k.value - p.value) / dt;
        let tolerance = 1e-4 * (1.0 + linear.abs());
        if k.in_slope.is_infinite() {
            out.extend([2.0, k.time, k.value]);
            *points += 1;
        } else if (p.out_slope - linear).abs() <= tolerance && (k.in_slope - linear).abs() <= tolerance {
            out.extend([0.0, k.time, k.value]);
            *points += 1;
        } else {
            let third = dt / 3.0;
            out.extend([1.0, p.time + third, p.value + p.out_slope * third, k.time - third, k.value - k.in_slope * third, k.time, k.value]);
            *points += 3;
        }
        *segment_count += 1;
    }
    let last = keys.last().unwrap();
    if last.time < duration || *segment_count == 0 {
        out.extend([0.0, duration.max(last.time + 1e-3), last.value]);
        *points += 1;
        *segment_count += 1;
    }
    out
}

pub(crate) fn motion3_json(clip: &UnityValue, targets: &HashMap<u32, String>, asset_manager: &AssetManager, asset_name: &str) -> Option<Vec<u8>> {
    let Some(UnityValue::Array(bindings)) = clip.get("m_ClipBindingConstant")?.get("genericBindings") else { return None };
    let muscle = clip.get("m_MuscleClip")?;
    let data = muscle.get("m_Clip")?.get("data")?;
    let start = num(muscle.get("m_StartTime")).unwrap_or(0.0);
    let duration = (num(muscle.get("m_StopTime")).unwrap_or(0.0) - start).max(0.0);
    let streamed_count = data.get("m_StreamedClip").and_then(|s| num(s.get("curveCount"))).unwrap_or(0.0) as usize;
    let dense = data.get("m_DenseClip");
    let dense_count = dense.and_then(|d| num(d.get("m_CurveCount"))).unwrap_or(0.0) as usize;
    let mut curves: BTreeMap<usize, Vec<Key>> = BTreeMap::new();
    streamed_keys(&words(data.get("m_StreamedClip").and_then(|s| s.get("data"))), &mut curves);
    if let Some(dense) = dense {
        dense_keys(dense, streamed_count, &mut curves);
    }
    for (i, value) in floats(data.get("m_ConstantClip").and_then(|c| c.get("data"))).into_iter().enumerate() {
        curves.insert(streamed_count + dense_count + i, vec![Key { time: start, value, in_slope: 0.0, out_slope: 0.0 }]);
    }
    let mut json_curves = Vec::new();
    let (mut points, mut segment_total) = (0, 0);
    let mut index = 0;
    for binding in bindings {
        let curve = index;
        index += binding_dimension(binding);
        let Some(target) = binding_target(binding, asset_manager, asset_name) else { continue };
        let id = if target == "Model" {
            "Opacity".to_string()
        } else {
            let Some(path) = binding.get("path").and_then(|v| v.as_i64()) else { continue };
            let Some(name) = targets.get(&(path as u32)) else { continue };
            name.clone()
        };
        let Some(keys) = curves.get_mut(&curve).filter(|k| !k.is_empty()) else { continue };
        for key in keys.iter_mut() {
            key.time = (key.time - start).max(0.0);
        }
        let mut segment_count = 0;
        let segs = segments(keys, duration, &mut points, &mut segment_count);
        segment_total += segment_count;
        json_curves.push(serde_json::json!({ "Target": target, "Id": id, "Segments": segs }));
    }
    if json_curves.is_empty() {
        return None;
    }
    crate::export_common::sort_motion_curves(&mut json_curves);
    let looped = num(muscle.get("m_LoopTime")).is_some_and(|v| v != 0.0);
    let fps = num(clip.get("m_SampleRate")).filter(|r| *r > 0.0).unwrap_or(30.0);
    serde_json::to_vec_pretty(&serde_json::json!({
        "Version": 3,
        "Meta": {
            "Duration": duration,
            "Fps": fps,
            "Loop": looped,
            "FadeInTime": 0.0,
            "FadeOutTime": 0.0,
            "AreBeziersRestricted": true,
            "CurveCount": json_curves.len(),
            "TotalSegmentCount": segment_total,
            "TotalPointCount": points,
            "UserDataCount": 0,
            "TotalUserDataSize": 0
        },
        "Curves": json_curves,
        "UserData": []
    }))
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: Vec<(&str, UnityValue)>) -> UnityValue {
        UnityValue::Map(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    fn binding(path: &str, attribute: &[u8]) -> UnityValue {
        map(vec![
            ("typeID", UnityValue::Int32(114)),
            ("path", UnityValue::UInt32(crc32fast::hash(path.as_bytes()))),
            ("attribute", UnityValue::UInt32(crc32fast::hash(attribute))),
            ("script", UnityValue::PPtr { file_id: 0, path_id: 0 }),
        ])
    }

    fn key(index: u32, coeff: [f32; 4]) -> Vec<u32> {
        std::iter::once(index).chain(coeff.iter().map(|c| c.to_bits())).collect()
    }

    #[test]
    fn converts_streamed_and_constant_curves() {
        let mut stream = vec![f32::NEG_INFINITY.to_bits(), 1];
        stream.extend(key(0, [0.0, 0.0, 0.0, 0.0]));
        stream.extend([0f32.to_bits(), 1]);
        stream.extend(key(0, [0.0, 0.0, 2.0, 0.0]));
        stream.extend([1f32.to_bits(), 1]);
        stream.extend(key(0, [0.0, 0.0, 0.0, 2.0]));
        stream.extend([2f32.to_bits(), 1]);
        stream.extend(key(0, [0.0, 0.0, 0.0, 5.0]));
        stream.extend([f32::INFINITY.to_bits(), 0]);
        let clip = map(vec![
            ("m_SampleRate", UnityValue::Float(30.0)),
            ("m_ClipBindingConstant", map(vec![("genericBindings", UnityValue::Array(vec![binding("Parameters/ParamA", b"Value"), binding("Parts/PartB", b"Opacity"), binding("Missing", b"Value")]))])),
            ("m_MuscleClip", map(vec![
                ("m_StartTime", UnityValue::Float(0.0)),
                ("m_StopTime", UnityValue::Float(3.0)),
                ("m_LoopTime", UnityValue::Boolean(true)),
                ("m_Clip", map(vec![("data", map(vec![
                    ("m_StreamedClip", map(vec![("curveCount", UnityValue::UInt32(1)), ("data", UnityValue::Array(stream.into_iter().map(UnityValue::UInt32).collect()))])),
                    ("m_DenseClip", map(vec![("m_CurveCount", UnityValue::UInt32(0)), ("m_FrameCount", UnityValue::Int32(0)), ("m_SampleArray", UnityValue::Array(Vec::new()))])),
                    ("m_ConstantClip", map(vec![("data", UnityValue::Array(vec![UnityValue::Float(0.5), UnityValue::Float(1.0)]))])),
                ]))])),
            ])),
        ]);
        let mut targets = HashMap::new();
        for path in ["ParamA", "Parameters/ParamA", "PartB", "Parts/PartB"] {
            targets.insert(crc32fast::hash(path.as_bytes()), path.rsplit('/').next().unwrap().to_string());
        }
        let json: serde_json::Value = serde_json::from_slice(&motion3_json(&clip, &targets, &AssetManager::new(), "a").unwrap()).unwrap();
        assert_eq!(json["Meta"]["Loop"], true);
        assert_eq!(json["Meta"]["FadeInTime"], 0.0);
        assert_eq!(json["Meta"]["FadeOutTime"], 0.0);
        assert_eq!(json["Meta"]["CurveCount"], 2);
        assert_eq!(json["Meta"]["TotalSegmentCount"], 4);
        assert_eq!(json["Meta"]["TotalPointCount"], 6);
        assert_eq!(json["Curves"][0]["Target"], "Parameter");
        assert_eq!(json["Curves"][0]["Id"], "ParamA");
        assert_eq!(json["Curves"][0]["Segments"], serde_json::json!([0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 2.0, 5.0, 0.0, 3.0, 5.0]));
        assert_eq!(json["Curves"][1]["Target"], "PartOpacity");
        assert_eq!(json["Curves"][1]["Id"], "PartB");
        assert_eq!(json["Curves"][1]["Segments"], serde_json::json!([0.0, 0.5, 0.0, 3.0, 0.5]));
    }

    #[test]
    fn curves_are_grouped_by_target() {
        let curve = |target: &str, id: &str| serde_json::json!({ "Target": target, "Id": id });
        let mut curves = vec![curve("Parameter", "a"), curve("PartOpacity", "b"), curve("Model", "Opacity"), curve("Parameter", "c"), curve("PartOpacity", "d")];
        crate::export_common::sort_motion_curves(&mut curves);
        let ids: Vec<&str> = curves.iter().map(|c| c["Id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["Opacity", "a", "c", "b", "d"]);
    }
}
