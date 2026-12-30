use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::assets::AssetManager;
use crate::bundle::BundleFile;
use crate::metadata::Metadata;
use crate::objectreader::ObjectReader;
use crate::reader::ByteSource;
use crate::value::UnityValue;

const MAGIC: &[u8] = b"UnityFS\0";
const GLOBALS: &str = "globalgamemanagers";
const LEAVES: &[i32] = &[28, 43, 48, 49, 74, 83, 90, 115, 128, 142, 147];

pub type Target = (String, i64);

pub fn is_player_data(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0; MAGIC.len()];
    let has_magic = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == MAGIC;
    has_magic && BundleFile::open_path(path).is_ok_and(|bundle| bundle.nodes.iter().any(|n| n.name == GLOBALS))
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

    pub fn open_reachable(path: &Path, targets: HashSet<Target>) -> Result<Self, String> {
        Metadata::open(path)?.keep_reachable(targets).into_assets()
    }
}

impl Metadata {
    fn keep_reachable(mut self, targets: HashSet<Target>) -> Self {
        let by_name: HashMap<String, usize> = self.files.iter().enumerate().map(|(n, f)| (key_of(&f.name), n)).collect();
        let mut stack: Vec<(usize, i64)> = targets.into_iter().filter_map(|(name, id)| Some((*by_name.get(&name)?, id))).collect();
        let mut seen: HashSet<(usize, i64)> = stack.iter().copied().collect();
        let mut kept: Vec<Vec<ObjectReader>> = self.files.iter().map(|_| Vec::new()).collect();
        while let Some((n, id)) = stack.pop() {
            let entry = &self.files[n];
            let known = entry.file.object_map.get(&id).map(|&i| &entry.file.objects[i]);
            let Some(object) = known.map(|o| ObjectReader { serialized_type: o.serialized_type.clone(), ..*o }).or_else(|| entry.file.table_objects([id].into_iter()).pop()) else { continue };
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
    use crate::metadata::{MetadataFile, Source};
    use crate::reader::Endian;
    use crate::serializedfile::{FileIdentifier, SerializedFile, SerializedType, TypeTreeNode};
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
        let assets = player().keep_reachable(targets).into_assets().unwrap();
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

    #[test]
    fn targets_name_the_file_and_the_object() {
        let mut assets = AssetManager::new();
        assets.add_file("model".to_string(), file(&[(1, MATERIAL, 1, 7), (2, MATERIAL, 0, 1), (3, TEXTURE, 1, 9)], &["Library/Shared.assets"]).0);
        assert_eq!(assets.external_targets(), HashSet::from([("shared.assets".to_string(), 7)]));
    }
}
