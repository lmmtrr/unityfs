use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use crate::assets::AssetManager;
use crate::cubism_clip::{dense_keys, floats, num, streamed_keys, words, Key};
use crate::unity_version::UnityVersion;
use crate::value::UnityValue;

#[derive(Default)]
pub struct ClipNames {
    paths: HashMap<u32, String>,
    attributes: HashMap<u32, String>,
    materials: HashMap<u32, String>,
    templates: Vec<String>,
    array_cache: std::sync::Mutex<HashMap<u32, Option<String>>>,
}

const INDEX: &str = "[#]";

fn match_indices(parts: &[&str], hasher: crc32fast::Hasher, limit: usize, target: u32, indices: &mut Vec<usize>) -> bool {
    let mut hasher = hasher;
    hasher.update(parts[0].as_bytes());
    if parts.len() == 1 {
        return hasher.finalize() == target;
    }
    for i in 0..limit {
        let mut next = hasher.clone();
        next.update(format!("[{}]", i).as_bytes());
        indices.push(i);
        if match_indices(&parts[1..], next, limit, target, indices) {
            return true;
        }
        indices.pop();
    }
    false
}

const KNOWN_ATTRIBUTES: [&str; 33] = [
    "m_IsActive", "m_Enabled", "m_Color.r", "m_Color.g", "m_Color.b", "m_Color.a", "m_CookieSize", "m_DrawHalo", "m_Intensity", "m_Range",
    "m_Shadows.m_Strength", "m_Shadows.m_Bias", "m_Shadows.m_NormalBias", "m_Shadows.m_NearPlane", "m_SpotAngle", "m_ColorTemperature",
    "m_ReceiveShadows", "m_SortingOrder", "m_LocalPosition.z", "m_AnchoredPosition.x", "m_AnchoredPosition.y", "m_AnchorMin.x", "m_AnchorMin.y",
    "m_AnchorMax.x", "m_AnchorMax.y", "m_SizeDelta.x", "m_SizeDelta.y", "m_Pivot.x", "m_Pivot.y", "m_Parameters.widthMultiplier", "m_Weight",
    "m_FlipX", "m_FlipY",
];

const MESH_SKIP: [&str; 13] = ["m_VertexData", "m_IndexBuffer", "m_CompressedMesh", "m_BakedConvexCollisionMesh", "m_BakedTriangleCollisionMesh", "m_SubMeshes", "m_BindPose", "m_BoneNameHashes", "m_Skin", "vertices", "shapes", "fullWeights", "m_StreamData"];

impl ClipNames {
    pub fn new() -> Self {
        let mut names = ClipNames::default();
        for name in KNOWN_ATTRIBUTES {
            names.attributes.insert(crc32fast::hash(name.as_bytes()), name.to_string());
        }
        names
    }

    pub fn collect(am: &AssetManager) -> Self {
        let mut names = Self::new();
        names.add_from(am);
        names
    }

    pub fn add_files(&mut self, paths: &[std::path::PathBuf], wanted: &Wanted) {
        let mut idle = 0;
        let mut progressed = false;
        for path in paths {
            let before = self.unresolved(wanted);
            if before == 0 || (progressed && idle >= 8) {
                break;
            }
            let mut am = AssetManager::new();
            if am.add_dependency(path).is_ok() && !am.files.is_empty() {
                self.add_from(&am);
            }
            if self.unresolved(wanted) < before {
                progressed = true;
                idle = 0;
            } else {
                idle += 1;
            }
        }
    }

    pub fn unresolved(&self, wanted: &Wanted) -> usize {
        wanted.paths.iter().filter(|h| !self.paths.contains_key(h)).count() + wanted.shapes.iter().filter(|h| !self.attributes.contains_key(h)).count()
    }

    pub fn add_from(&mut self, am: &AssetManager) {
        let names = self;
        let managed = crate::managed::installed();
        let mut seen_types = std::collections::HashSet::new();
        for (file, sf) in &am.files {
            let mut nodes: HashMap<i64, (String, i64)> = HashMap::new();
            for obj in &sf.objects {
                match obj.class_id {
                    114 if sf.enable_type_tree => {
                        let Some(t) = &obj.serialized_type else { continue };
                        if seen_types.insert(t.nodes.as_ptr() as usize) {
                            names.add_field_paths(&t.nodes);
                        }
                    }
                    115 if !sf.enable_type_tree => {
                        let Some(managed) = &managed else { continue };
                        let Ok(script) = am.read_object_value(file, 0, obj.path_id) else { continue };
                        let text = |key: &str| script.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let base = crate::fallback_typetree::get_fallback_nodes(114, &sf.unity_version);
                        if let Some(generated) = managed.type_tree(&text("m_AssemblyName"), &text("m_Namespace"), &text("m_ClassName"), &sf.unity_version, &base) {
                            names.add_field_paths(&generated);
                        }
                    }
                    4 | 224 => {
                        let Ok(transform) = am.read_object_value(file, 0, obj.path_id) else { continue };
                        let Some(UnityValue::PPtr { path_id: go, .. }) = transform.get("m_GameObject") else { continue };
                        let father = match transform.get("m_Father") {
                            Some(UnityValue::PPtr { path_id, .. }) => *path_id,
                            _ => 0,
                        };
                        let Ok(go) = am.read_object_skipping(file, 0, *go, &["m_Component"]) else { continue };
                        let Some(name) = go.get("m_Name").and_then(|n| n.as_str()) else { continue };
                        nodes.insert(obj.path_id, (name.to_string(), father));
                    }
                    90 => {
                        let Ok(avatar) = am.read_object_skipping(file, 0, obj.path_id, &["m_Avatar"]) else { continue };
                        let Some(UnityValue::Array(tos)) = avatar.get("m_TOS") else { continue };
                        for pair in tos {
                            if let (Some(hash), Some(path)) = (pair.get("first").and_then(|v| v.as_i64()), pair.get("second").and_then(|v| v.as_str())) {
                                names.paths.insert(hash as u32, path.to_string());
                            }
                        }
                    }
                    43 => {
                        let Ok(mesh) = am.read_object_skipping(file, 0, obj.path_id, &MESH_SKIP) else { continue };
                        let Some(UnityValue::Array(channels)) = mesh.get("m_Shapes").and_then(|s| s.get("channels")) else { continue };
                        for name in channels.iter().filter_map(|c| c.get("name").and_then(|n| n.as_str())) {
                            let attribute = format!("blendShape.{}", name);
                            names.attributes.insert(crc32fast::hash(attribute.as_bytes()), attribute);
                        }
                    }
                    21 => {
                        let Ok(material) = am.read_object_value(file, 0, obj.path_id) else { continue };
                        let Some(saved) = material.get("m_SavedProperties") else { continue };
                        for group in ["m_TexEnvs", "m_Floats", "m_Colors", "m_Ints"] {
                            let Some(UnityValue::Array(entries)) = saved.get(group) else { continue };
                            for name in entries.iter().filter_map(|e| e.get("first").and_then(|n| n.as_str())) {
                                names.materials.insert(crc32fast::hash(name.as_bytes()) & 0x0FFF_FFFF, name.to_string());
                                if group == "m_TexEnvs" {
                                    for suffix in ["_ST", "_TexelSize", "_HDR"] {
                                        let full = format!("{}{}", name, suffix);
                                        names.materials.insert(crc32fast::hash(full.as_bytes()) & 0x0FFF_FFFF, full);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            for (name, father) in nodes.values() {
                let mut path = name.clone();
                names.paths.insert(crc32fast::hash(path.as_bytes()), path.clone());
                let mut current = *father;
                let mut depth = 0;
                while let Some((parent, next)) = nodes.get(&current).filter(|_| depth < 64) {
                    path = format!("{}/{}", parent, path);
                    names.paths.insert(crc32fast::hash(path.as_bytes()), path.clone());
                    current = *next;
                    depth += 1;
                }
            }
        }
    }

    fn add_field_paths(&mut self, nodes: &[crate::serializedfile::TypeTreeNode]) {
        let mut stack: Vec<String> = Vec::new();
        let mut blocked: Option<i8> = None;
        for node in nodes.iter().skip(1) {
            let level = node.m_Level;
            if blocked.is_some_and(|b| level > b) {
                continue;
            }
            blocked = None;
            if level < 1 {
                break;
            }
            stack.truncate(level as usize - 1);
            if node.m_Type == "string" || node.m_Type.starts_with("PPtr<") {
                blocked = Some(level);
            }
            if node.m_Type == "Array" {
                stack.push("Array".to_string());
                continue;
            }
            let in_array = stack.last().is_some_and(|s| s == "Array");
            if in_array && node.m_Name == "size" {
                continue;
            }
            stack.push(if in_array { format!("data{}", INDEX) } else { node.m_Name.clone() });
            let path = stack.join(".");
            if path.contains(INDEX) {
                if !self.templates.contains(&path) {
                    self.templates.push(path);
                }
            } else {
                self.attributes.entry(crc32fast::hash(path.as_bytes())).or_insert(path);
            }
        }
    }

    fn array_attribute(&self, attribute: u32) -> Option<String> {
        if let Some(hit) = self.array_cache.lock().unwrap().get(&attribute) {
            return hit.clone();
        }
        let found = self.search_templates(attribute);
        self.array_cache.lock().unwrap().insert(attribute, found.clone());
        found
    }

    fn search_templates(&self, attribute: u32) -> Option<String> {
        for template in &self.templates {
            let parts: Vec<&str> = template.split(INDEX).collect();
            let limit = match parts.len() - 1 {
                1 => 1024,
                2 => 64,
                _ => 16,
            };
            let mut indices = Vec::new();
            if match_indices(&parts, crc32fast::Hasher::new(), limit, attribute, &mut indices) {
                let mut out = parts[0].to_string();
                for (i, part) in indices.iter().zip(&parts[1..]) {
                    out.push_str(&format!("[{}]{}", i, part));
                }
                return Some(out);
            }
        }
        None
    }

    fn path(&self, hash: u32) -> String {
        if hash == 0 {
            return String::new();
        }
        self.paths.get(&hash).cloned().unwrap_or_else(|| format!("path_{}", hash))
    }

    fn attribute(&self, type_id: i32, custom: i64, attribute: u32) -> String {
        match custom {
            21 => return format!("m_Materials.Array.data[{}]", attribute),
            23 if attribute == 0 => return "m_Sprite".to_string(),
            22 => {
                let Some(property) = self.materials.get(&(attribute & 0x0FFF_FFFF)) else { return format!("material.{}", attribute) };
                if attribute & 0x8000_0000 != 0 {
                    return format!("material.{}", property);
                }
                let rgba = attribute & 0x4000_0000 != 0;
                let component = ["xr", "yg", "zb", "wa"][(attribute >> 28 & 3) as usize].as_bytes()[rgba as usize] as char;
                return format!("material.{}.{}", property, component);
            }
            _ => {}
        }
        if let Some(name) = self.attributes.get(&attribute) {
            return name.clone();
        }
        if type_id == 114 || custom == 24 {
            if let Some(name) = self.array_attribute(attribute) {
                return name;
            }
        }
        if type_id == 137 || custom == 20 {
            return format!("blendShape.{}", attribute);
        }
        format!("missed_{}", attribute)
    }
}

const BONES: [&str; 25] = [
    "Hips", "LeftUpperLeg", "RightUpperLeg", "LeftLowerLeg", "RightLowerLeg", "LeftFoot", "RightFoot", "Spine", "Chest", "UpperChest", "Neck", "Head",
    "LeftShoulder", "RightShoulder", "LeftUpperArm", "RightUpperArm", "LeftLowerArm", "RightLowerArm", "LeftHand", "RightHand", "LeftToes", "RightToes",
    "LeftEye", "RightEye", "Jaw",
];

const MUSCLES: [&str; 55] = [
    "Spine Front-Back", "Spine Left-Right", "Spine Twist Left-Right", "Chest Front-Back", "Chest Left-Right", "Chest Twist Left-Right",
    "UpperChest Front-Back", "UpperChest Left-Right", "UpperChest Twist Left-Right", "Neck Nod Down-Up", "Neck Tilt Left-Right", "Neck Turn Left-Right",
    "Head Nod Down-Up", "Head Tilt Left-Right", "Head Turn Left-Right", "Left Eye Down-Up", "Left Eye In-Out", "Right Eye Down-Up", "Right Eye In-Out",
    "Jaw Close", "Jaw Left-Right", "Left Upper Leg Front-Back", "Left Upper Leg In-Out", "Left Upper Leg Twist In-Out", "Left Lower Leg Stretch",
    "Left Lower Leg Twist In-Out", "Left Foot Up-Down", "Left Foot Twist In-Out", "Left Toes Up-Down", "Right Upper Leg Front-Back",
    "Right Upper Leg In-Out", "Right Upper Leg Twist In-Out", "Right Lower Leg Stretch", "Right Lower Leg Twist In-Out", "Right Foot Up-Down",
    "Right Foot Twist In-Out", "Right Toes Up-Down", "Left Shoulder Down-Up", "Left Shoulder Front-Back", "Left Arm Down-Up", "Left Arm Front-Back",
    "Left Arm Twist In-Out", "Left Forearm Stretch", "Left Forearm Twist In-Out", "Left Hand Down-Up", "Left Hand In-Out", "Right Shoulder Down-Up",
    "Right Shoulder Front-Back", "Right Arm Down-Up", "Right Arm Front-Back", "Right Arm Twist In-Out", "Right Forearm Stretch",
    "Right Forearm Twist In-Out", "Right Hand Down-Up", "Right Hand In-Out",
];

const LIMBS: [&str; 4] = ["LeftFoot", "RightFoot", "LeftHand", "RightHand"];
const FINGERS: [&str; 5] = ["Thumb", "Index", "Middle", "Ring", "Little"];
const FINGER_DOFS: [&str; 4] = ["1 Stretched", "Spread", "2 Stretched", "3 Stretched"];
const TDOF_BONES: [usize; 21] = [7, 8, 9, 10, 11, 1, 3, 5, 20, 2, 4, 6, 21, 12, 14, 16, 18, 13, 15, 17, 19];
const TRANSFORM_POSTFIX: [&str; 7] = ["T.x", "T.y", "T.z", "Q.x", "Q.y", "Q.z", "Q.w"];
const MUSCLE_START: usize = 42;
const FINGER_START: usize = MUSCLE_START + MUSCLES.len();
const TDOF_START: usize = FINGER_START + 40;

fn modern(version: &UnityVersion, at_least: (u16, u16)) -> bool {
    version.is_empty() || *version >= at_least
}

#[derive(Default)]
pub struct Wanted {
    paths: std::collections::HashSet<u32>,
    shapes: std::collections::HashSet<u32>,
}

impl Wanted {
    pub fn len(&self) -> usize {
        self.paths.len() + self.shapes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub fn wanted_paths(am: &AssetManager) -> Wanted {
    let mut wanted = Wanted::default();
    for (file, sf) in &am.files {
        for obj in sf.objects.iter().filter(|o| o.class_id == 74) {
            let Ok(clip) = am.read_object_skipping(file, 0, obj.path_id, &["m_MuscleClip", "m_Events"]) else { continue };
            let Some(UnityValue::Array(bindings)) = clip.get("m_ClipBindingConstant").and_then(|c| c.get("genericBindings")) else { continue };
            for binding in bindings {
                let hash = binding.get("path").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
                let type_id = binding.get("typeID").and_then(|v| v.as_i64()).unwrap_or(0);
                if hash != 0 && type_id != 95 {
                    wanted.paths.insert(hash);
                }
                if type_id == 137 || binding.get("customType").and_then(|v| v.as_i64()) == Some(20) {
                    wanted.shapes.insert(binding.get("attribute").and_then(|v| v.as_i64()).unwrap_or(0) as u32);
                }
            }
        }
    }
    wanted
}

pub fn muscle_name(index: usize, version: &UnityVersion) -> Option<String> {
    let mut index = index;
    if index >= MUSCLE_START + 6 && !modern(version, (5, 6)) {
        index += 3;
    }
    if index >= TDOF_START {
        let mut bone = (index - TDOF_START) / 3;
        let axis = (index - TDOF_START) % 3;
        if !modern(version, (5, 6)) && bone >= 2 {
            bone += 1;
        }
        if !modern(version, (2017, 3)) {
            for threshold in [4, 6, 10, 14, 18] {
                if bone >= threshold {
                    bone += if threshold == 4 { 1 } else { 3 };
                }
            }
        }
        index = TDOF_START + bone * 3 + axis;
    }
    Some(match index {
        0..7 => format!("Motion{}", TRANSFORM_POSTFIX[index]),
        7..14 => format!("Root{}", TRANSFORM_POSTFIX[index - 7]),
        14..MUSCLE_START => format!("{}{}", LIMBS[(index - 14) / 7], TRANSFORM_POSTFIX[(index - 14) % 7]),
        MUSCLE_START..FINGER_START => MUSCLES[index - MUSCLE_START].to_string(),
        FINGER_START..TDOF_START => {
            let delta = index - FINGER_START;
            format!("{}.{}.{}", LIMBS[2 + delta / 20], FINGERS[delta % 20 / 4], FINGER_DOFS[delta % 4])
        }
        _ => {
            let bone = TDOF_BONES.get((index - TDOF_START) / 3)?;
            format!("{}TDOF.{}", BONES[*bone], ["x", "y", "z"][(index - TDOF_START) % 3])
        }
    })
}

const DEFAULT_ROTATION_ORDER: i64 = 4;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Rotation,
    Euler,
    Position,
    Scale,
    Float,
}

impl Kind {
    fn dimension(self) -> usize {
        match self {
            Kind::Rotation => 4,
            Kind::Float => 1,
            _ => 3,
        }
    }
}

struct VecKey {
    time: f32,
    value: [f32; 4],
    in_slope: [f32; 4],
    out_slope: [f32; 4],
}

struct Curve {
    kind: Kind,
    path: String,
    attribute: String,
    class_id: i64,
    script: Option<(i32, i64)>,
    rotation_order: i64,
    keys: Vec<VecKey>,
}

struct PPtrCurve {
    path: String,
    attribute: String,
    class_id: i64,
    script: Option<(i32, i64)>,
    keys: Vec<(f32, i32, i64)>,
}

fn pptr(value: Option<&UnityValue>) -> Option<(i32, i64)> {
    match value? {
        UnityValue::PPtr { file_id, path_id } => Some((*file_id, *path_id)),
        _ => None,
    }
}

fn sample(keys: &[Key], time: f32) -> (f32, f32, f32) {
    let Some(first) = keys.first() else { return (0.0, 0.0, 0.0) };
    if let Some(key) = keys.iter().find(|k| (k.time - time).abs() <= 1e-6) {
        return (key.value, key.in_slope, key.out_slope);
    }
    if time <= first.time {
        return (first.value, 0.0, 0.0);
    }
    let Some(next) = keys.iter().position(|k| k.time > time) else { return (keys[keys.len() - 1].value, 0.0, 0.0) };
    let (p, k) = (&keys[next - 1], &keys[next]);
    let dt = k.time - p.time;
    if !p.out_slope.is_finite() || !k.in_slope.is_finite() || dt <= 0.0 {
        return (p.value, 0.0, 0.0);
    }
    let s = (time - p.time) / dt;
    let (s2, s3) = (s * s, s * s * s);
    let value = (2.0 * s3 - 3.0 * s2 + 1.0) * p.value + (s3 - 2.0 * s2 + s) * dt * p.out_slope + (-2.0 * s3 + 3.0 * s2) * k.value + (s3 - s2) * dt * k.in_slope;
    let slope = ((6.0 * s2 - 6.0 * s) * p.value + (3.0 * s2 - 4.0 * s + 1.0) * dt * p.out_slope + (-6.0 * s2 + 6.0 * s) * k.value + (3.0 * s2 - 2.0 * s) * dt * k.in_slope) / dt;
    (value, slope, slope)
}

fn merge(components: &[&[Key]]) -> Vec<VecKey> {
    let mut times: Vec<f32> = components.iter().flat_map(|c| c.iter().map(|k| k.time)).collect();
    times.sort_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
    times
        .into_iter()
        .map(|time| {
            let mut key = VecKey { time, value: [0.0; 4], in_slope: [0.0; 4], out_slope: [0.0; 4] };
            for (i, keys) in components.iter().enumerate() {
                (key.value[i], key.in_slope[i], key.out_slope[i]) = sample(keys, time);
            }
            key
        })
        .collect()
}

fn clip_curves(inner: &UnityValue, start: f32, stop: f32) -> BTreeMap<usize, Vec<Key>> {
    let data = inner.get("data").filter(|d| d.get("m_StreamedClip").is_some() || d.get("m_DenseClip").is_some()).unwrap_or(inner);
    let streamed_count = data.get("m_StreamedClip").and_then(|s| num(s.get("curveCount"))).unwrap_or(0.0) as usize;
    let dense = data.get("m_DenseClip");
    let dense_count = dense.and_then(|d| num(d.get("m_CurveCount"))).unwrap_or(0.0) as usize;
    let mut curves: BTreeMap<usize, Vec<Key>> = BTreeMap::new();
    streamed_keys(&words(data.get("m_StreamedClip").and_then(|s| s.get("data"))), &mut curves);
    for keys in curves.values_mut() {
        keys.retain(|k| k.time > -1e30 && k.time < 1e30);
    }
    if let Some(dense) = dense {
        dense_keys(dense, streamed_count, &mut curves);
    }
    for (i, value) in floats(data.get("m_ConstantClip").and_then(|c| c.get("data"))).into_iter().enumerate() {
        let mut keys = vec![Key { time: start, value, in_slope: 0.0, out_slope: 0.0 }];
        if stop > start {
            keys.push(Key { time: stop, value, in_slope: 0.0, out_slope: 0.0 });
        }
        curves.insert(streamed_count + dense_count + i, keys);
    }
    curves
}

fn muscle_curves(clip: &UnityValue, names: &ClipNames, version: &UnityVersion, out: &mut Vec<Curve>, pptrs: &mut Vec<PPtrCurve>) {
    let Some(UnityValue::Array(bindings)) = clip.get("m_ClipBindingConstant").and_then(|c| c.get("genericBindings")) else { return };
    let mapping: Vec<Option<(i32, i64)>> = match clip.get("m_ClipBindingConstant").and_then(|c| c.get("pptrCurveMapping")) {
        Some(UnityValue::Array(items)) => items.iter().map(|v| pptr(Some(v))).collect(),
        _ => Vec::new(),
    };
    let Some(muscle) = clip.get("m_MuscleClip") else { return };
    let Some(inner) = muscle.get("m_Clip") else { return };
    let start = num(muscle.get("m_StartTime")).unwrap_or(0.0);
    let stop = num(muscle.get("m_StopTime")).unwrap_or(start);
    let curves = clip_curves(inner, start, stop);
    let empty: Vec<Key> = Vec::new();
    let mut index = 0;
    for binding in bindings {
        let type_id = binding.get("typeID").and_then(|v| v.as_i64()).unwrap_or(0);
        let attribute = binding.get("attribute").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
        let custom = binding.get("customType").and_then(|v| v.as_i64()).unwrap_or(0);
        let kind = match (type_id, attribute) {
            (4, 1) => Kind::Position,
            (4, 2) => Kind::Rotation,
            (4, 3) => Kind::Scale,
            (4, 4) => Kind::Euler,
            _ => Kind::Float,
        };
        let base = index;
        index += kind.dimension();
        let script = pptr(binding.get("script")).filter(|s| s.1 != 0);
        if binding.get("isPPtrCurve").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
            let mut keys: Vec<(f32, i32, i64)> = Vec::new();
            for key in curves.get(&base).unwrap_or(&empty) {
                let Some(Some((file_id, path_id))) = mapping.get(key.value.round().max(0.0) as usize) else { continue };
                if keys.last().is_none_or(|k| (k.1, k.2) != (*file_id, *path_id)) {
                    keys.push((key.time, *file_id, *path_id));
                }
            }
            if !keys.is_empty() {
                let path = names.path(binding.get("path").and_then(|v| v.as_i64()).unwrap_or(0) as u32);
                let attribute = names.attribute(type_id as i32, custom, attribute);
                pptrs.push(PPtrCurve { path, attribute, class_id: type_id, script, keys });
            }
            continue;
        }
        let components: Vec<&[Key]> = (base..index).map(|i| curves.get(&i).unwrap_or(&empty).as_slice()).collect();
        if components.iter().all(|c| c.is_empty()) {
            continue;
        }
        let path_hash = binding.get("path").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
        let (path, attribute) = if kind != Kind::Float {
            (names.path(path_hash), String::new())
        } else if type_id == 95 && (custom == 8 || attribute < 1000) {
            match muscle_name(attribute as usize, version) {
                Some(name) => (String::new(), name),
                None => (String::new(), format!("missed_{}", attribute)),
            }
        } else {
            (names.path(path_hash), names.attribute(type_id as i32, custom, attribute))
        };
        out.push(Curve { kind, path, attribute, class_id: type_id, script, rotation_order: if kind == Kind::Euler { custom } else { DEFAULT_ROTATION_ORDER }, keys: merge(&components) });
    }
}

fn vector(value: Option<&UnityValue>) -> [f32; 4] {
    match value {
        Some(v @ UnityValue::Map(_)) => ["x", "y", "z", "w"].map(|c| num(v.get(c)).unwrap_or(0.0)),
        other => [num(other).unwrap_or(0.0), 0.0, 0.0, 0.0],
    }
}

fn stored_pptr_curves(clip: &UnityValue, out: &mut Vec<PPtrCurve>) {
    let Some(UnityValue::Array(items)) = clip.get("m_PPtrCurves") else { return };
    for item in items {
        let Some(UnityValue::Array(keys)) = item.get("curve") else { continue };
        let keys: Vec<(f32, i32, i64)> = keys.iter().filter_map(|k| pptr(k.get("value")).map(|(f, p)| (num(k.get("time")).unwrap_or(0.0), f, p))).collect();
        if keys.is_empty() {
            continue;
        }
        out.push(PPtrCurve {
            path: item.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            attribute: item.get("attribute").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            class_id: item.get("classID").and_then(|v| v.as_i64()).unwrap_or(0),
            script: pptr(item.get("script")).filter(|s| s.1 != 0),
            keys,
        });
    }
}

fn referenced_objects(clip: &UnityValue, version: &UnityVersion) -> Vec<(i32, i64)> {
    let (mut curves, mut pptrs) = (Vec::new(), Vec::new());
    muscle_curves(clip, &ClipNames::new(), version, &mut curves, &mut pptrs);
    stored_curves(clip, &mut curves);
    stored_pptr_curves(clip, &mut pptrs);
    let mut refs: Vec<(i32, i64)> = pptrs.iter().flat_map(|c| c.keys.iter().map(|k| (k.1, k.2))).collect();
    refs.extend(curves.iter().filter_map(|c| c.script).chain(pptrs.iter().filter_map(|c| c.script)));
    let mut seen = std::collections::HashSet::new();
    refs.retain(|r| seen.insert(*r));
    refs
}

fn write_pptr_curves(out: &mut String, curves: &[PPtrCurve]) {
    if curves.is_empty() {
        out.push_str("  m_PPtrCurves: []\n");
        return;
    }
    out.push_str("  m_PPtrCurves:\n");
    for curve in curves {
        out.push_str("  - curve:\n");
        for (time, _, path_id) in &curve.keys {
            let _ = writeln!(out, "    - time: {}\n      value: {{fileID: {}}}", float(*time), path_id);
        }
        let _ = writeln!(out, "    attribute: {}\n    path: {}\n    classID: {}\n    script: {{fileID: {}}}", scalar(&curve.attribute), scalar(&curve.path), curve.class_id, curve.script.map_or(0, |s| s.1));
    }
}

pub fn pptr_references(clip: &UnityValue, version: &UnityVersion, am: &AssetManager, file: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for (file_id, path_id) in referenced_objects(clip, version) {
        {
            let (source, kind) = match am.resolve_pptr(file, file_id, path_id) {
                Some((source, obj)) => (source.to_string(), obj.type_name().to_string()),
                None => (String::new(), "?".to_string()),
            };
            let name = am.read_object_skipping(file, file_id, path_id, &["m_RD", "m_Rect", "m_VertexData", "image data", "m_StreamData"]).ok().and_then(|v| v.get("m_Name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).or_else(|| v.get("m_ClassName").and_then(|n| n.as_str())).map(str::to_string)).unwrap_or_default();
            lines.push(format!("fileID: {}\t{}\t{}\t{}", path_id, kind, name, source));
        }
    }
    lines
}

#[derive(Clone, Copy, Debug)]
pub struct PositionRange {
    pub path: u32,
    pub low: [f32; 3],
    pub high: [f32; 3],
}

fn generic_bindings(clip: &UnityValue) -> &[UnityValue] {
    match clip.get("m_ClipBindingConstant").and_then(|c| c.get("genericBindings")) {
        Some(UnityValue::Array(bindings)) => bindings,
        _ => &[],
    }
}

fn binding_target(binding: &UnityValue) -> (i64, i64) {
    let field = |name: &str| binding.get(name).and_then(|v| v.as_i64()).unwrap_or(0);
    (field("typeID"), field("attribute"))
}

pub fn position_paths(clip: &UnityValue) -> Vec<u32> {
    let mut paths: Vec<u32> = match clip.get("m_PositionCurves") {
        Some(UnityValue::Array(curves)) => curves.iter().filter_map(|c| c.get("path").and_then(|p| p.as_str())).map(|p| crc32fast::hash(p.as_bytes())).collect(),
        _ => Vec::new(),
    };
    if paths.is_empty() {
        let bindings = generic_bindings(clip).iter().filter(|b| binding_target(b) == (4, 1));
        paths = bindings.map(|b| b.get("path").and_then(|v| v.as_i64()).unwrap_or(0) as u32).collect();
    }
    paths.retain(|p| *p != 0);
    paths.sort_unstable();
    paths
}

pub fn position_ranges(clip: &UnityValue) -> Vec<PositionRange> {
    let mut stored = Vec::new();
    stored_curves(clip, &mut stored);
    let mut out: Vec<PositionRange> = stored
        .iter()
        .filter(|c| c.kind == Kind::Position && !c.keys.is_empty())
        .map(|c| {
            let edge = |pick: fn(f32, f32) -> f32| std::array::from_fn(|i| c.keys.iter().map(|k| k.value[i]).reduce(pick).unwrap_or(0.0));
            PositionRange { path: crc32fast::hash(c.path.as_bytes()), low: edge(f32::min), high: edge(f32::max) }
        })
        .collect();
    let Some(inner) = clip.get("m_MuscleClip").and_then(|m| m.get("m_Clip")).filter(|_| out.is_empty()) else { return out };
    let curves = clip_curves(inner, 0.0, 0.0);
    let mut index = 0;
    for binding in generic_bindings(clip) {
        let target = binding_target(binding);
        let base = index;
        index += match target {
            (4, 2) => 4,
            (4, 1 | 3 | 4) => 3,
            _ => 1,
        };
        if target != (4, 1) {
            continue;
        }
        let edge = |i: usize, pick: fn(f32, f32) -> f32| curves.get(&(base + i)).and_then(|keys| keys.iter().map(|k| k.value).reduce(pick));
        let (Some(low), Some(high)) = (vector3(|i| edge(i, f32::min)), vector3(|i| edge(i, f32::max))) else { continue };
        out.push(PositionRange { path: binding.get("path").and_then(|v| v.as_i64()).unwrap_or(0) as u32, low, high });
    }
    out.retain(|p| p.path != 0);
    out
}

fn vector3(at: impl Fn(usize) -> Option<f32>) -> Option<[f32; 3]> {
    Some([at(0)?, at(1)?, at(2)?])
}

fn stored_curves(clip: &UnityValue, out: &mut Vec<Curve>) {
    for (field, kind) in [("m_RotationCurves", Kind::Rotation), ("m_EulerCurves", Kind::Euler), ("m_PositionCurves", Kind::Position), ("m_ScaleCurves", Kind::Scale), ("m_FloatCurves", Kind::Float)] {
        let Some(UnityValue::Array(items)) = clip.get(field) else { continue };
        for item in items {
            let Some(UnityValue::Array(keys)) = item.get("curve").and_then(|c| c.get("m_Curve")) else { continue };
            let keys = keys
                .iter()
                .map(|k| VecKey { time: num(k.get("time")).unwrap_or(0.0), value: vector(k.get("value")), in_slope: vector(k.get("inSlope")), out_slope: vector(k.get("outSlope")) })
                .collect();
            out.push(Curve {
                kind,
                path: item.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                attribute: item.get("attribute").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                class_id: item.get("classID").and_then(|v| v.as_i64()).unwrap_or(0),
                script: pptr(item.get("script")).filter(|s| s.1 != 0),
                rotation_order: item.get("curve").and_then(|c| c.get("m_RotationOrder")).and_then(|v| v.as_i64()).unwrap_or(DEFAULT_ROTATION_ORDER),
                keys,
            });
        }
    }
}

fn float(v: f32) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v.is_infinite() {
        if v > 0.0 { "Infinity".to_string() } else { "-Infinity".to_string() }
    } else if v == 0.0 {
        "0".to_string()
    } else {
        format!("{}", v)
    }
}

fn components(values: &[f32; 4], dimension: usize) -> String {
    if dimension == 1 {
        return float(values[0]);
    }
    let parts: Vec<String> = ["x", "y", "z", "w"].iter().zip(values).take(dimension).map(|(c, v)| format!("{}: {}", c, float(*v))).collect();
    format!("{{{}}}", parts.join(", "))
}

fn scalar(text: &str) -> String {
    let plain = !text.is_empty()
        && !text.starts_with([' ', '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`'])
        && !text.ends_with(' ')
        && !text.contains(": ")
        && !text.contains(" #")
        && !text.chars().any(|c| c.is_control());
    if plain || text.is_empty() {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

fn write_curves(out: &mut String, field: &str, curves: &[Curve], kind: Kind) {
    let items: Vec<&Curve> = curves.iter().filter(|c| c.kind == kind).collect();
    if items.is_empty() {
        let _ = writeln!(out, "  {}: []", field);
        return;
    }
    let _ = writeln!(out, "  {}:", field);
    let dimension = kind.dimension();
    let weight = components(&[0.33333334; 4], dimension);
    for curve in items {
        out.push_str("  - curve:\n      serializedVersion: 2\n");
        if curve.keys.is_empty() {
            out.push_str("      m_Curve: []\n");
        } else {
            out.push_str("      m_Curve:\n");
        }
        for key in &curve.keys {
            let _ = writeln!(out, "      - serializedVersion: 3\n        time: {}\n        value: {}\n        inSlope: {}\n        outSlope: {}\n        tangentMode: 0\n        weightedMode: 0\n        inWeight: {}\n        outWeight: {}", float(key.time), components(&key.value, dimension), components(&key.in_slope, dimension), components(&key.out_slope, dimension), weight, weight);
        }
        let _ = writeln!(out, "      m_PreInfinity: 2\n      m_PostInfinity: 2\n      m_RotationOrder: {}", curve.rotation_order);
        if kind == Kind::Float {
            let _ = writeln!(out, "    attribute: {}\n    path: {}\n    classID: {}\n    script: {{fileID: {}}}", scalar(&curve.attribute), scalar(&curve.path), curve.class_id, curve.script.map_or(0, |s| s.1));
        } else {
            let _ = writeln!(out, "    path: {}", scalar(&curve.path));
        }
    }
}

fn flag(value: Option<&UnityValue>) -> i32 {
    num(value).is_some_and(|v| v != 0.0) as i32
}

fn number(value: Option<&UnityValue>) -> String {
    float(num(value).unwrap_or(0.0))
}

pub fn anim_yaml(clip: &UnityValue, names: &ClipNames, version: &UnityVersion) -> Option<String> {
    let name = clip.get("m_Name").and_then(|v| v.as_str())?;
    let mut curves = Vec::new();
    let mut pptrs = Vec::new();
    muscle_curves(clip, names, version, &mut curves, &mut pptrs);
    stored_curves(clip, &mut curves);
    stored_pptr_curves(clip, &mut pptrs);
    let muscle = clip.get("m_MuscleClip");
    let has_root = curves.iter().any(|c| c.kind == Kind::Float && c.class_id == 95 && (c.attribute.starts_with("RootT.") || c.attribute.starts_with("RootQ.")));
    let has_motion = curves.iter().any(|c| c.kind == Kind::Float && c.class_id == 95 && (c.attribute.starts_with("MotionT.") || c.attribute.starts_with("MotionQ.")));
    let mut out = String::from("%YAML 1.1\n%TAG !u! tag:unity3d.com,2011:\n--- !u!74 &7400000\nAnimationClip:\n  m_ObjectHideFlags: 0\n  m_CorrespondingSourceObject: {fileID: 0}\n  m_PrefabInstance: {fileID: 0}\n  m_PrefabAsset: {fileID: 0}\n");
    let _ = writeln!(out, "  m_Name: {}\n  serializedVersion: 6\n  m_Legacy: {}\n  m_Compressed: 0\n  m_UseHighQualityCurve: {}", scalar(name), flag(clip.get("m_Legacy")), clip.get("m_UseHighQualityCurve").map_or(1, |v| flag(Some(v))));
    write_curves(&mut out, "m_RotationCurves", &curves, Kind::Rotation);
    out.push_str("  m_CompressedRotationCurves: []\n");
    write_curves(&mut out, "m_EulerCurves", &curves, Kind::Euler);
    write_curves(&mut out, "m_PositionCurves", &curves, Kind::Position);
    write_curves(&mut out, "m_ScaleCurves", &curves, Kind::Scale);
    write_curves(&mut out, "m_FloatCurves", &curves, Kind::Float);
    write_pptr_curves(&mut out, &pptrs);
    let bounds = clip.get("m_Bounds");
    let _ = writeln!(
        out,
        "  m_SampleRate: {}\n  m_WrapMode: {}\n  m_Bounds:\n    m_Center: {}\n    m_Extent: {}\n  m_ClipBindingConstant:\n    genericBindings: []\n    pptrCurveMapping: []",
        float(num(clip.get("m_SampleRate")).unwrap_or(60.0)),
        num(clip.get("m_WrapMode")).unwrap_or(0.0) as i32,
        components(&vector(bounds.and_then(|b| b.get("m_Center"))), 3),
        components(&vector(bounds.and_then(|b| b.get("m_Extent"))), 3),
    );
    out.push_str("  m_AnimationClipSettings:\n    serializedVersion: 2\n    m_AdditiveReferencePoseClip: {fileID: 0}\n    m_AdditiveReferencePoseTime: 0\n");
    let _ = writeln!(out, "    m_StartTime: {}\n    m_StopTime: {}\n    m_OrientationOffsetY: {}\n    m_Level: {}\n    m_CycleOffset: {}\n    m_HasAdditiveReferencePose: 0", number(muscle.and_then(|m| m.get("m_StartTime"))), number(muscle.and_then(|m| m.get("m_StopTime"))), number(muscle.and_then(|m| m.get("m_OrientationOffsetY"))), number(muscle.and_then(|m| m.get("m_Level"))), number(muscle.and_then(|m| m.get("m_CycleOffset"))));
    for field in ["m_LoopTime", "m_LoopBlend", "m_LoopBlendOrientation", "m_LoopBlendPositionY", "m_LoopBlendPositionXZ", "m_KeepOriginalOrientation", "m_KeepOriginalPositionY", "m_KeepOriginalPositionXZ", "m_HeightFromFeet", "m_Mirror"] {
        let _ = writeln!(out, "    {}: {}", field, flag(muscle.and_then(|m| m.get(field))));
    }
    out.push_str("  m_EditorCurves: []\n  m_EulerEditorCurves: []\n");
    let _ = writeln!(out, "  m_HasGenericRootTransform: {}\n  m_HasMotionFloatCurves: {}", has_root as i32, has_motion as i32);
    match clip.get("m_Events") {
        Some(UnityValue::Array(events)) if !events.is_empty() => {
            out.push_str("  m_Events:\n");
            for event in events {
                let _ = writeln!(
                    out,
                    "  - time: {}\n    functionName: {}\n    data: {}\n    objectReferenceParameter: {{fileID: 0}}\n    floatParameter: {}\n    intParameter: {}\n    messageOptions: {}",
                    number(event.get("time")),
                    scalar(event.get("functionName").and_then(|v| v.as_str()).unwrap_or("")),
                    scalar(event.get("data").and_then(|v| v.as_str()).unwrap_or("")),
                    number(event.get("floatParameter")),
                    num(event.get("intParameter")).unwrap_or(0.0) as i64,
                    num(event.get("messageOptions")).unwrap_or(0.0) as i64,
                );
            }
        }
        _ => out.push_str("  m_Events: []\n"),
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: Vec<(&str, UnityValue)>) -> UnityValue {
        UnityValue::Map(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    fn binding(type_id: i32, path: u32, attribute: u32, custom: u8) -> UnityValue {
        map(vec![("typeID", UnityValue::Int32(type_id)), ("path", UnityValue::UInt32(path)), ("attribute", UnityValue::UInt32(attribute)), ("customType", UnityValue::UInt8(custom)), ("isPPtrCurve", UnityValue::UInt8(0))])
    }

    #[test]
    fn muscle_names_follow_unity_layout() {
        let v = UnityVersion::empty();
        assert_eq!(muscle_name(0, &v).as_deref(), Some("MotionT.x"));
        assert_eq!(muscle_name(13, &v).as_deref(), Some("RootQ.w"));
        assert_eq!(muscle_name(14, &v).as_deref(), Some("LeftFootT.x"));
        assert_eq!(muscle_name(42, &v).as_deref(), Some("Spine Front-Back"));
        assert_eq!(muscle_name(96, &v).as_deref(), Some("Right Hand In-Out"));
        assert_eq!(muscle_name(97, &v).as_deref(), Some("LeftHand.Thumb.1 Stretched"));
        assert_eq!(muscle_name(136, &v).as_deref(), Some("RightHand.Little.3 Stretched"));
        assert_eq!(muscle_name(137, &v).as_deref(), Some("SpineTDOF.x"));
        assert_eq!(muscle_name(199, &v).as_deref(), Some("RightHandTDOF.z"));
        assert_eq!(muscle_name(200, &v), None);
    }

    #[test]
    fn writes_transform_blendshape_and_muscle_curves() {
        let mut names = ClipNames::new();
        names.paths.insert(crc32fast::hash(b"Body"), "Body".to_string());
        names.paths.insert(crc32fast::hash(b"Hips/Spine"), "Hips/Spine".to_string());
        names.attributes.insert(crc32fast::hash(b"blendShape.smile"), "blendShape.smile".to_string());
        let rotation = binding(4, crc32fast::hash(b"Hips/Spine"), 2, 4);
        let shape = binding(137, crc32fast::hash(b"Body"), crc32fast::hash(b"blendShape.smile"), 20);
        let jaw = binding(95, 0, 61, 8);
        let samples = [0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.5, 0.0, 0.0, 1.0, 1.0, 0.25];
        let clip = map(vec![
            ("m_Name", UnityValue::String("Wave: test".to_string())),
            ("m_SampleRate", UnityValue::Float(30.0)),
            ("m_ClipBindingConstant", map(vec![("genericBindings", UnityValue::Array(vec![rotation, shape, jaw]))])),
            ("m_MuscleClip", map(vec![
                ("m_StartTime", UnityValue::Float(0.0)),
                ("m_StopTime", UnityValue::Float(1.0)),
                ("m_LoopTime", UnityValue::Boolean(true)),
                ("m_Clip", map(vec![("data", map(vec![
                    ("m_StreamedClip", map(vec![("curveCount", UnityValue::UInt32(0)), ("data", UnityValue::Array(Vec::new()))])),
                    ("m_DenseClip", map(vec![
                        ("m_CurveCount", UnityValue::UInt32(6)),
                        ("m_FrameCount", UnityValue::Int32(2)),
                        ("m_SampleRate", UnityValue::Float(1.0)),
                        ("m_BeginTime", UnityValue::Float(0.0)),
                        ("m_SampleArray", UnityValue::Array(samples.iter().map(|v| UnityValue::Float(*v)).collect())),
                    ])),
                    ("m_ConstantClip", map(vec![("data", UnityValue::Array(Vec::new()))])),
                ]))])),
            ])),
        ]);
        let yaml = anim_yaml(&clip, &names, &UnityVersion::empty()).unwrap();
        assert!(yaml.starts_with("%YAML 1.1\n%TAG !u! tag:unity3d.com,2011:\n--- !u!74 &7400000\nAnimationClip:\n"));
        assert!(yaml.contains("  m_Name: 'Wave: test'\n"));
        assert!(yaml.contains("        time: 1\n        value: {x: 0.5, y: 0, z: 0, w: 1}\n        inSlope: {x: 0.5, y: 0, z: 0, w: 0}\n"));
        assert!(yaml.contains("    path: Hips/Spine\n"));
        assert!(yaml.contains("    attribute: blendShape.smile\n    path: Body\n    classID: 137\n"));
        assert!(yaml.contains("    attribute: Jaw Close\n    path: \n    classID: 95\n"));
        assert!(yaml.contains("    m_LoopTime: 1\n"));
        assert!(yaml.contains("  m_HasGenericRootTransform: 0\n"));
    }

    #[test]
    fn euler_curves_keep_the_rotation_order_of_the_binding() {
        let clip = map(vec![
            ("m_Name", UnityValue::String("turn".to_string())),
            ("m_ClipBindingConstant", map(vec![("genericBindings", UnityValue::Array(vec![binding(4, 1, 4, 0), binding(4, 2, 4, 4), binding(4, 3, 2, 0)]))])),
            ("m_MuscleClip", map(vec![
                ("m_StopTime", UnityValue::Float(1.0)),
                ("m_Clip", map(vec![("data", map(vec![
                    ("m_StreamedClip", map(vec![("curveCount", UnityValue::UInt32(0)), ("data", UnityValue::Array(Vec::new()))])),
                    ("m_ConstantClip", map(vec![("data", UnityValue::Array(vec![UnityValue::Float(1.0); 10]))])),
                ]))])),
            ])),
        ]);
        let yaml = anim_yaml(&clip, &ClipNames::new(), &UnityVersion::empty()).unwrap();
        let orders: Vec<&str> = yaml.lines().filter_map(|line| line.trim().strip_prefix("m_RotationOrder: ")).collect();
        assert_eq!(orders, ["4", "0", "4"]);
    }

    #[test]
    fn writes_pptr_curves_from_mapping() {
        let mut names = ClipNames::new();
        names.paths.insert(crc32fast::hash(b"Face"), "Face".to_string());
        let mut sprite = binding(212, crc32fast::hash(b"Face"), 0, 23);
        if let UnityValue::Map(m) = &mut sprite {
            m.insert("isPPtrCurve".to_string(), UnityValue::UInt8(1));
        }
        let samples = [0.0, 0.0, 1.0, 1.0];
        let clip = map(vec![
            ("m_Name", UnityValue::String("blink".to_string())),
            ("m_ClipBindingConstant", map(vec![
                ("genericBindings", UnityValue::Array(vec![sprite])),
                ("pptrCurveMapping", UnityValue::Array(vec![UnityValue::PPtr { file_id: 0, path_id: 11 }, UnityValue::PPtr { file_id: 1, path_id: -22 }])),
            ])),
            ("m_MuscleClip", map(vec![
                ("m_StartTime", UnityValue::Float(0.0)),
                ("m_StopTime", UnityValue::Float(0.75)),
                ("m_Clip", map(vec![("data", map(vec![
                    ("m_StreamedClip", map(vec![("curveCount", UnityValue::UInt32(0)), ("data", UnityValue::Array(Vec::new()))])),
                    ("m_DenseClip", map(vec![
                        ("m_CurveCount", UnityValue::UInt32(1)),
                        ("m_FrameCount", UnityValue::Int32(4)),
                        ("m_SampleRate", UnityValue::Float(4.0)),
                        ("m_BeginTime", UnityValue::Float(0.0)),
                        ("m_SampleArray", UnityValue::Array(samples.iter().map(|v| UnityValue::Float(*v)).collect())),
                    ])),
                ]))])),
            ])),
        ]);
        let yaml = anim_yaml(&clip, &names, &UnityVersion::empty()).unwrap();
        assert!(yaml.contains("  m_PPtrCurves:\n  - curve:\n    - time: 0\n      value: {fileID: 11}\n    - time: 0.5\n      value: {fileID: -22}\n    attribute: m_Sprite\n    path: Face\n    classID: 212\n"));
        assert!(yaml.contains("  m_FloatCurves: []\n"));
        let refs = pptr_references(&clip, &UnityVersion::empty(), &AssetManager::new(), "none");
        assert_eq!(refs, vec!["fileID: 11\t?\t\t", "fileID: -22\t?\t\t"]);
    }

    fn tree(nodes: &[(&str, &str, i8)]) -> Vec<crate::serializedfile::TypeTreeNode> {
        nodes.iter().map(|(t, n, l)| crate::serializedfile::TypeTreeNode { m_Version: 1, m_Level: *l, m_IsArray: *t == "Array", m_TypeStrOffset: 0, m_NameStrOffset: 0, m_ByteSize: -1, m_Index: 0, m_MetaFlag: 0, m_RefTypeHash: 0, m_Type: t.to_string(), m_Name: n.to_string() }).collect()
    }

    #[test]
    fn resolves_monobehaviour_field_curves() {
        let mut names = ClipNames::new();
        names.add_field_paths(&tree(&[
            ("MonoBehaviour", "Base", 0),
            ("UInt8", "m_Enabled", 1),
            ("PPtr<Sprite>", "icon", 1),
            ("int", "m_FileID", 2),
            ("SInt64", "m_PathID", 2),
            ("ColorRGBA", "tint", 1),
            ("float", "r", 2),
            ("vector", "frames", 1),
            ("Array", "Array", 2),
            ("int", "size", 3),
            ("float", "data", 3),
            ("float", "speed", 1),
            ("vector", "slots", 1),
            ("Array", "Array", 2),
            ("int", "size", 3),
            ("Slot", "data", 3),
            ("Vector2f", "offset", 4),
            ("float", "x", 5),
            ("float", "y", 5),
            ("vector", "weights", 4),
            ("Array", "Array", 5),
            ("int", "size", 6),
            ("float", "data", 6),
        ]));
        for path in ["m_Enabled", "icon", "tint", "tint.r", "frames", "speed"] {
            assert_eq!(names.attributes.get(&crc32fast::hash(path.as_bytes())).map(String::as_str), Some(path));
        }
        assert!(!names.attributes.contains_key(&crc32fast::hash(b"icon.m_FileID")));
        assert!(!names.attributes.contains_key(&crc32fast::hash(b"frames.size")));
        assert_eq!(names.array_attribute(crc32fast::hash(b"frames.Array.data[37]")).as_deref(), Some("frames.Array.data[37]"));
        assert_eq!(names.array_attribute(crc32fast::hash(b"slots.Array.data[2].offset.y")).as_deref(), Some("slots.Array.data[2].offset.y"));
        assert_eq!(names.array_attribute(crc32fast::hash(b"slots.Array.data[1].weights.Array.data[5]")).as_deref(), Some("slots.Array.data[1].weights.Array.data[5]"));
        assert_eq!(names.array_attribute(crc32fast::hash(b"frames.Array.data[5000]")), None);
        let mut icon = binding(114, 0, crc32fast::hash(b"icon"), 24);
        let mut speed = binding(114, 0, crc32fast::hash(b"speed"), 24);
        for (b, flag) in [(&mut icon, 1u8), (&mut speed, 0u8)] {
            if let UnityValue::Map(m) = b {
                m.insert("isPPtrCurve".to_string(), UnityValue::UInt8(flag));
                m.insert("script".to_string(), UnityValue::PPtr { file_id: 0, path_id: 99 });
            }
        }
        let clip = map(vec![
            ("m_Name", UnityValue::String("ui".to_string())),
            ("m_ClipBindingConstant", map(vec![
                ("genericBindings", UnityValue::Array(vec![speed, icon])),
                ("pptrCurveMapping", UnityValue::Array(vec![UnityValue::PPtr { file_id: 0, path_id: 5 }])),
            ])),
            ("m_MuscleClip", map(vec![
                ("m_Clip", map(vec![("data", map(vec![
                    ("m_StreamedClip", map(vec![("curveCount", UnityValue::UInt32(0)), ("data", UnityValue::Array(Vec::new()))])),
                    ("m_DenseClip", map(vec![("m_CurveCount", UnityValue::UInt32(0)), ("m_FrameCount", UnityValue::Int32(0)), ("m_SampleArray", UnityValue::Array(Vec::new()))])),
                    ("m_ConstantClip", map(vec![("data", UnityValue::Array(vec![UnityValue::Float(2.0), UnityValue::Float(0.0)]))])),
                ]))])),
            ])),
        ]);
        let yaml = anim_yaml(&clip, &names, &UnityVersion::empty()).unwrap();
        assert!(yaml.contains("    attribute: speed\n    path: \n    classID: 114\n    script: {fileID: 99}\n"));
        assert!(yaml.contains("      value: {fileID: 5}\n    attribute: icon\n    path: \n    classID: 114\n    script: {fileID: 99}\n"));
        let refs = pptr_references(&clip, &UnityVersion::empty(), &AssetManager::new(), "none");
        assert_eq!(refs, vec!["fileID: 5\t?\t\t", "fileID: 99\t?\t\t"]);
    }

    #[test]
    fn position_ranges_cover_every_kind_of_curve() {
        let float = UnityValue::Float;
        let clip = map(vec![
            ("m_ClipBindingConstant", map(vec![("genericBindings", UnityValue::Array(vec![binding(4, 5, 1, 0), binding(4, 5, 2, 0), binding(4, 6, 1, 0)]))])),
            ("m_MuscleClip", map(vec![("m_Clip", map(vec![("data", map(vec![
                ("m_StreamedClip", map(vec![("curveCount", UnityValue::UInt32(0)), ("data", UnityValue::Array(Vec::new()))])),
                ("m_DenseClip", map(vec![
                    ("m_CurveCount", UnityValue::UInt32(3)),
                    ("m_FrameCount", UnityValue::Int32(2)),
                    ("m_SampleArray", UnityValue::Array([1.0, 2.0, 3.0, -1.0, 4.0, 3.0].map(float).to_vec())),
                ])),
                ("m_ConstantClip", map(vec![("data", UnityValue::Array([0.0, 0.0, 0.0, 1.0, 7.0, 8.0, 9.0].map(float).to_vec()))])),
            ]))]))])),
        ]);
        let found: Vec<_> = position_ranges(&clip).into_iter().map(|p| (p.path, p.low, p.high)).collect();
        assert_eq!(found, [(5, [-1.0, 2.0, 3.0], [1.0, 4.0, 3.0]), (6, [7.0, 8.0, 9.0], [7.0, 8.0, 9.0])]);
        assert_eq!(position_paths(&clip), [5, 6]);
    }

    #[test]
    fn keeps_legacy_curves() {
        let key = map(vec![("time", UnityValue::Float(0.5)), ("value", UnityValue::Float(2.0)), ("inSlope", UnityValue::Float(f32::INFINITY)), ("outSlope", UnityValue::Float(0.0))]);
        let clip = map(vec![
            ("m_Name", UnityValue::String("legacy".to_string())),
            ("m_Legacy", UnityValue::Boolean(true)),
            ("m_PPtrCurves", UnityValue::Array(vec![map(vec![
                ("curve", UnityValue::Array(vec![map(vec![("time", UnityValue::Float(0.25)), ("value", UnityValue::PPtr { file_id: 0, path_id: 7 })])])),
                ("attribute", UnityValue::String("m_Sprite".to_string())),
                ("path", UnityValue::String("".to_string())),
                ("classID", UnityValue::Int32(212)),
            ])])),
            ("m_FloatCurves", UnityValue::Array(vec![map(vec![
                ("curve", map(vec![("m_Curve", UnityValue::Array(vec![key]))])),
                ("attribute", UnityValue::String("m_IsActive".to_string())),
                ("path", UnityValue::String("A/B".to_string())),
                ("classID", UnityValue::Int32(1)),
            ])])),
        ]);
        let yaml = anim_yaml(&clip, &ClipNames::new(), &UnityVersion::empty()).unwrap();
        assert!(yaml.contains("  m_Legacy: 1\n"));
        assert!(yaml.contains("        time: 0.5\n        value: 2\n        inSlope: Infinity\n"));
        assert!(yaml.contains("    attribute: m_IsActive\n    path: A/B\n    classID: 1\n"));
        assert!(yaml.contains("  m_RotationCurves: []\n"));
        assert!(yaml.contains("    - time: 0.25\n      value: {fileID: 7}\n    attribute: m_Sprite\n    path: \n    classID: 212\n"));
    }
}
