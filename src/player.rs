use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::assets::{AssetManager, map_file};
use crate::bundle::BundleFile;
use crate::metadata::{Metadata, MetadataFile, Source, looks_like_old_serialized_file, looks_like_serialized_file};
use crate::objectreader::ObjectReader;
use crate::reader::{ByteSource, Reader};
use crate::serializedfile::SerializedFile;
use crate::unity_version::UnityVersion;
use crate::value::UnityValue;

const MAGIC: &[u8] = b"UnityFS\0";
pub const GLOBALS: &str = "globalgamemanagers";
const OLD_GLOBALS: &str = "mainData";
const RESOURCES: [&str; 2] = [".ress", ".resource"];
const ANIMATOR: i32 = 95;
const LEAVES: &[i32] = &[28, 43, 48, 49, 74, 83, 90, 115, 128, 142, 147];

pub type Target = (String, i64);

pub fn is_player_data(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0; MAGIC.len()];
    let has_magic = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == MAGIC;
    has_magic && BundleFile::open_path(path).is_ok_and(|bundle| bundle.nodes.iter().any(|n| n.name == GLOBALS))
}

pub fn is_globals(name: &str) -> bool {
    name == GLOBALS || name == OLD_GLOBALS
}

pub fn is_in_player_folder(path: &Path) -> bool {
    path.parent().is_some_and(|dir| [GLOBALS, OLD_GLOBALS].iter().any(|name| dir.join(name).is_file()))
}

fn files_beside(path: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = std::fs::read_dir(path.parent().ok_or("no folder")?).map_err(|e| e.to_string())?;
    let mut files: Vec<(String, PathBuf)> = entries.flatten().filter(|e| e.path().is_file()).map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
    files.sort();
    Ok(files)
}

fn is_resource(name: &str) -> bool {
    let name = name.to_lowercase();
    RESOURCES.iter().any(|end| name.ends_with(end))
}

fn key_of(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_lowercase()
}

fn pointers(value: &UnityValue, out: &mut Vec<(i32, i64)>) {
    match value {
        UnityValue::PPtr { file_id, path_id } if *path_id != 0 => out.push((*file_id, *path_id)),
        UnityValue::Array(items) => items.iter().for_each(|v| pointers(v, out)),
        UnityValue::Map(map) => map.values().for_each(|v| pointers(v, out)),
        _ => {}
    }
}

impl AssetManager {
    pub fn external_targets(&self) -> HashSet<Target> {
        let mut found = HashSet::new();
        for (name, file) in &self.files {
            for object in file.objects.iter().filter(|o| !LEAVES.contains(&o.class_id)) {
                let Ok(value) = self.read_object_value(name, 0, object.path_id) else { continue };
                let mut links = Vec::new();
                pointers(&value, &mut links);
                found.extend(links.into_iter().filter_map(|(file_id, path_id)| {
                    let external = file.externals.get(usize::try_from(file_id).ok()?.checked_sub(1)?)?;
                    Some((key_of(&external.path_name), path_id))
                }));
            }
        }
        found
    }

    pub(crate) fn add_player_resources(&mut self, path: &Path) -> Result<(), String> {
        for (name, path) in files_beside(path)?.into_iter().filter(|(name, _)| is_resource(name)) {
            self.add_raw_file(name, map_file(&path)?);
        }
        Ok(())
    }

    pub fn stored_id(&self, path_id: i64) -> Option<(&str, i64)> {
        let (name, file) = self.files.iter().find(|(_, file)| file.object_map.contains_key(&path_id))?;
        Some((name, path_id - file.numbering.as_ref().map_or(0, |n| n.own)))
    }

    pub fn open_reachable(path: &Path, targets: HashSet<Target>) -> Result<Self, String> {
        Metadata::open(path)?.keep_reachable(targets, None).into_assets()
    }
}

pub const NUMBERS_PER_FILE: i64 = 1 << 40;

pub struct Numbering {
    own: i64,
    externals: Vec<i64>,
}

impl Numbering {
    pub(crate) fn apply(&self, value: &mut UnityValue) {
        match value {
            UnityValue::PPtr { file_id, path_id } if *path_id != 0 => {
                let base = usize::try_from(*file_id).ok().and_then(|i| i.checked_sub(1).map_or(Some(&self.own), |i| self.externals.get(i)));
                *path_id += base.copied().unwrap_or(0);
            }
            UnityValue::Array(items) => items.iter_mut().for_each(|v| self.apply(v)),
            UnityValue::Map(map) => map.values_mut().for_each(|v| self.apply(v)),
            _ => {}
        }
    }
}

struct SceneModel {
    file: usize,
    objects: HashSet<i64>,
}

impl MetadataFile {
    pub fn target_of(&self, pointer: &UnityValue) -> Option<Target> {
        let UnityValue::PPtr { file_id, path_id } = pointer else { return None };
        let file = match usize::try_from(*file_id).ok()? {
            0 => key_of(&self.name),
            i => key_of(&self.file.externals.get(i - 1)?.path_name),
        };
        (*path_id != 0).then_some((file, *path_id))
    }
}

impl Metadata {
    pub fn is_player(&self) -> bool {
        self.is_bundle() && self.files.iter().any(|f| is_globals(&f.name))
    }

    pub(crate) fn open_player_folder(path: &Path) -> Result<Self, String> {
        let (mut files, mut sources) = (Vec::new(), Vec::new());
        for (name, path) in files_beside(path)?.into_iter().filter(|(name, _)| !is_resource(name)) {
            let data = map_file(&path)?;
            if !looks_like_serialized_file(&data) && !looks_like_old_serialized_file(&data, data.len() as u64) {
                continue;
            }
            let Some(extent) = SerializedFile::metadata_extent(&data) else { continue };
            let head = data[..(extent as usize).min(data.len())].to_vec();
            files.push(MetadataFile { name, file: SerializedFile::read(&mut Reader::new(head, UnityVersion::default())), node: sources.len() });
            sources.push(data);
        }
        Ok(Self { source: Source::Entries(sources), prefab: None, files })
    }

    pub fn numbered(mut self) -> Self {
        if !self.is_player() {
            return self;
        }
        let bases: HashMap<String, i64> = self.files.iter().zip(1..).map(|(f, n)| (key_of(&f.name), n * NUMBERS_PER_FILE)).collect();
        let base_of = |name: &str| bases.get(&key_of(name)).copied().unwrap_or(0);
        for entry in &mut self.files {
            let own = base_of(&entry.name);
            let objects = entry.file.objects.iter().map(|o| ObjectReader { path_id: o.path_id + own, serialized_type: o.serialized_type.clone(), ..*o }).collect();
            let externals = entry.file.externals.iter().map(|e| base_of(&e.path_name)).collect();
            entry.file = entry.file.with_objects(ByteSource::from(Vec::new()), objects);
            entry.file.numbering = Some(Numbering { own, externals }.into());
        }
        self
    }

    pub(crate) fn into_scene_model(self, inner: &str, root: i64) -> Result<Self, String> {
        let file = self.files.iter().position(|f| f.name == inner).ok_or_else(|| format!("{inner} not found"))?;
        let numbered = self.numbered();
        let root = root + numbered.files[file].file.numbering.as_ref().map_or(0, |n| n.own);
        numbered.keep_scene_model(file, root)
    }

    fn keep_scene_model(self, file: usize, root: i64) -> Result<Self, String> {
        let inner = self.files[file].name.clone();
        if !self.files[file].file.object_map.contains_key(&root) {
            return Err(format!("object {root} not found in {inner}"));
        }
        let objects = self.objects_under(&self.files[file], root);
        let name = key_of(&inner);
        let mut targets: HashSet<Target> = objects.iter().map(|&id| (name.clone(), id)).collect();
        targets.extend(self.controllers_of_same_avatar(file, &objects));
        let mut kept = self.keep_reachable(targets, Some(SceneModel { file, objects }));
        kept.prefab = Some(root);
        Ok(kept)
    }

    fn controllers_of_same_avatar(&self, file: usize, objects: &HashSet<i64>) -> HashSet<Target> {
        let mut own = HashSet::new();
        let mut found = Vec::new();
        for (n, entry) in self.files.iter().enumerate() {
            for object in entry.file.objects.iter().filter(|o| o.class_id == ANIMATOR) {
                let Some(value) = self.read_value(entry, object) else { continue };
                let target = |field: &str| entry.target_of(value.get(field)?);
                let Some(avatar) = target("m_Avatar") else { continue };
                if n == file && objects.contains(&object.path_id) {
                    own.insert(avatar.clone());
                }
                found.extend(target("m_Controller").map(|controller| (avatar, controller)));
            }
        }
        found.into_iter().filter(|(avatar, _)| own.contains(avatar)).map(|(_, controller)| controller).collect()
    }

    fn keep_reachable(mut self, targets: HashSet<Target>, model: Option<SceneModel>) -> Self {
        let by_name: HashMap<String, usize> = self.files.iter().enumerate().map(|(n, f)| (key_of(&f.name), n)).collect();
        let mut stack: Vec<(usize, i64)> = targets.into_iter().filter_map(|(name, id)| Some((*by_name.get(&name)?, id))).collect();
        let mut seen: HashSet<(usize, i64)> = stack.iter().copied().collect();
        let mut kept: Vec<Vec<ObjectReader>> = self.files.iter().map(|_| Vec::new()).collect();
        while let Some((n, id)) = stack.pop() {
            let entry = &self.files[n];
            let known = entry.file.object_map.get(&id).map(|&i| &entry.file.objects[i]);
            let Some(object) = known.map(|o| ObjectReader { serialized_type: o.serialized_type.clone(), ..*o }).or_else(|| entry.file.table_objects([id].into_iter()).pop()) else { continue };
            let is_own = |m: &SceneModel| m.file == n && m.objects.contains(&id);
            if model.as_ref().is_some_and(|m| !is_own(m) && self.belongs_to_scene(entry, &object)) {
                continue;
            }
            if !LEAVES.contains(&object.class_id)
                && let Some(value) = self.read_value(entry, &object)
            {
                let mut links = Vec::new();
                pointers(&value, &mut links);
                stack.extend(links.into_iter().filter_map(|(file_id, path_id)| {
                    let target = match usize::try_from(file_id).ok()? {
                        0 => n,
                        i => *by_name.get(&key_of(&entry.file.externals.get(i - 1)?.path_name))?,
                    };
                    seen.insert((target, path_id)).then_some((target, path_id))
                }));
            }
            kept[n].push(object);
        }
        for (entry, mut objects) in self.files.iter_mut().zip(kept) {
            objects.sort_unstable_by_key(|o| o.byte_start);
            entry.file = entry.file.with_objects(ByteSource::from(Vec::new()), objects);
        }
        self.files.retain(|entry| !entry.file.objects.is_empty());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::Endian;
    use crate::serializedfile::{FileIdentifier, SerializedType, TypeTreeNode};
    use crate::version_detect::VersionOrigin;

    const MATERIAL: i32 = 21;
    const TEXTURE: i32 = 28;

    fn node(level: i8, kind: &str, name: &str, size: i32) -> TypeTreeNode {
        TypeTreeNode {
            m_Version: 1,
            m_Level: level,
            m_IsArray: false,
            m_TypeStrOffset: 0,
            m_NameStrOffset: 0,
            m_ByteSize: size,
            m_Index: 0,
            m_MetaFlag: 0,
            m_RefTypeHash: 0,
            m_Type: kind.to_string(),
            m_Name: name.to_string(),
        }
    }

    fn file(objects: &[(i64, i32, i32, i64)], externals: &[&str]) -> (SerializedFile, ByteSource) {
        let nodes: std::sync::Arc<[TypeTreeNode]> =
            vec![node(0, "Object", "Base", 12), node(1, "PPtr<Object>", "m_Link", 12), node(2, "int", "m_FileID", 4), node(2, "SInt64", "m_PathID", 8)].into();
        let mut data = Vec::new();
        let mut readers = Vec::new();
        for &(path_id, class_id, file_id, target) in objects {
            readers.push(ObjectReader {
                path_id,
                byte_start: data.len(),
                byte_size: 12,
                class_id,
                version: 21,
                serialized_type: Some(SerializedType { class_id, hash: [0; 16], nodes: nodes.clone() }),
            });
            data.extend(file_id.to_le_bytes());
            data.extend(target.to_le_bytes());
        }
        let file = SerializedFile {
            data: data.clone().into(),
            version: 21,
            endian: Endian::Little,
            unity_version: "2019.4.0f1".parse().unwrap(),
            version_origin: VersionOrigin::File,
            target_platform: 19,
            enable_type_tree: true,
            types: Vec::new(),
            object_map: readers.iter().enumerate().map(|(i, o)| (o.path_id, i)).collect(),
            objects: readers,
            table: None,
            externals: externals.iter().map(|p| FileIdentifier { guid: [0; 16], type_: 0, path_name: p.to_string() }).collect(),
            ref_types: Vec::new(),
            numbering: None,
        };
        (file, data.into())
    }

    fn player() -> Metadata {
        let level = file(&[(1, MATERIAL, 1, 7), (2, MATERIAL, 0, 3), (3, TEXTURE, 0, 4), (4, MATERIAL, 0, 0)], &["Library/Shared.assets"]);
        let shared = file(&[(7, MATERIAL, 0, 8), (8, MATERIAL, 0, 7), (9, MATERIAL, 0, 0)], &[]);
        let (mut files, mut sources) = (Vec::new(), Vec::new());
        for (node, (name, (file, data))) in [("level0", level), ("shared.assets", shared)].into_iter().enumerate() {
            files.push(MetadataFile { name: name.to_string(), file, node });
            sources.push(data);
        }
        Metadata { source: Source::Entries(sources), prefab: None, files }
    }

    fn kept(targets: &[(&str, i64)]) -> Vec<(String, Vec<i64>)> {
        let targets = targets.iter().map(|(name, id)| (name.to_string(), *id)).collect();
        let assets = player().keep_reachable(targets, None).into_assets().unwrap();
        let mut found: Vec<_> = assets.files.iter().map(|(name, f)| (name.clone(), f.objects.iter().map(|o| o.path_id).collect())).collect();
        found.sort();
        found
    }

    #[test]
    fn only_objects_reached_from_the_targets_are_kept() {
        assert_eq!(kept(&[("level0", 1)]), [("level0".to_string(), vec![1]), ("shared.assets".to_string(), vec![7, 8])]);
        assert_eq!(kept(&[("level0", 2)]), [("level0".to_string(), vec![2, 3])]);
        assert_eq!(kept(&[("level0", 99), ("other", 1)]), []);
    }

    fn scene() -> Metadata {
        let hero = file(&[(1, ANIMATOR, 1, 7), (2, MATERIAL, 1, 1)], &["shared.assets"]);
        let shared = file(&[(1, TEXTURE, 0, 0), (7, MATERIAL, 0, 1)], &[]);
        let globals = file(&[], &[]);
        let (mut files, mut sources) = (Vec::new(), Vec::new());
        for (node, (name, (file, data))) in [(GLOBALS, globals), ("level0", hero), ("shared.assets", shared)].into_iter().enumerate() {
            files.push(MetadataFile { name: name.to_string(), file, node });
            sources.push(data);
        }
        Metadata { source: Source::Entries(sources), prefab: None, files }
    }

    #[test]
    fn objects_of_a_player_get_numbers_of_their_own() {
        let meta = scene().numbered();
        let ids: Vec<i64> = meta.files.iter().flat_map(|f| f.file.objects.iter().map(|o| o.path_id)).collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4);
        let assets = meta.into_assets().unwrap();
        for (name, id, target) in [("level0", 2 * NUMBERS_PER_FILE + 2, 3 * NUMBERS_PER_FILE + 1), ("shared.assets", 3 * NUMBERS_PER_FILE + 7, 3 * NUMBERS_PER_FILE + 1)] {
            let value = assets.read_object_value(name, 0, id).unwrap();
            assert!(matches!(value.get("m_Link"), Some(UnityValue::PPtr { path_id, .. }) if *path_id == target));
            let Some(UnityValue::PPtr { file_id, path_id }) = value.get("m_Link") else { unreachable!() };
            assert!(assets.resolve_pptr(name, *file_id, *path_id).is_some());
        }
        assert_eq!(player().numbered().files[0].file.objects[0].path_id, 1);
    }

    #[test]
    fn a_number_is_traced_back_to_its_file() {
        let assets = scene().numbered().into_assets().unwrap();
        assert_eq!(assets.stored_id(3 * NUMBERS_PER_FILE + 7), Some(("shared.assets", 7)));
        assert_eq!(assets.stored_id(7), None);
        assert!(is_resource("sharedassets1.assets.resS") && !is_resource("sharedassets1.assets"));
    }

    #[test]
    fn a_scene_model_keeps_what_it_refers_to() {
        let kept = scene().into_scene_model("level0", 1).unwrap();
        let ids: Vec<(String, Vec<i64>)> = kept.files.iter().map(|f| (f.name.clone(), f.file.objects.iter().map(|o| o.path_id % NUMBERS_PER_FILE).collect())).collect();
        assert_eq!(ids, [("level0".to_string(), vec![1]), ("shared.assets".to_string(), vec![1, 7])]);
        assert_eq!(kept.prefab, Some(2 * NUMBERS_PER_FILE + 1));
        assert!(scene().into_scene_model("level0", 9).is_err() && scene().into_scene_model("level9", 1).is_err());
    }

    #[test]
    fn targets_name_the_file_and_the_object() {
        let mut assets = AssetManager::new();
        assets.add_file("model".to_string(), file(&[(1, MATERIAL, 1, 7), (2, MATERIAL, 0, 1), (3, TEXTURE, 1, 9)], &["Library/Shared.assets"]).0);
        assert_eq!(assets.external_targets(), HashSet::from([("shared.assets".to_string(), 7)]));
    }
}
