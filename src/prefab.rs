use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::assets::AssetManager;
use crate::metadata::{Metadata, MetadataFile, Source};
use crate::objectreader::ObjectReader;
use crate::reader::{ByteSource, Reader};
use crate::value::UnityValue;

const PATH_MARK: &str = "#prefab=";
const INNER_MARK: char = '@';
const GAME_OBJECT: i32 = 1;
const TRANSFORMS: [i32; 2] = [4, 224];
const ASSET_BUNDLE: i32 = 142;
const PRELOAD_SIZE: usize = 12;
const OBJECT_ALIGN: usize = 16;

pub fn path_of(file: &Path, path_id: i64) -> PathBuf {
    let mut path = file.as_os_str().to_owned();
    path.push(format!("{PATH_MARK}{path_id}"));
    path.into()
}

pub fn path_in(file: &Path, inner: &str, path_id: i64) -> PathBuf {
    let mut path = path_of(file, path_id).into_os_string();
    path.push(format!("{INNER_MARK}{inner}"));
    path.into()
}

pub struct PrefabId {
    pub path_id: i64,
    pub inner: Option<String>,
}

pub fn split_path(path: &Path) -> Option<(PathBuf, PrefabId)> {
    let (file, id) = path.to_str()?.rsplit_once(PATH_MARK)?;
    let (id, inner) = id.split_once(INNER_MARK).map_or((id, None), |(id, inner)| (id, Some(inner.to_string())));
    Some((file.into(), PrefabId { path_id: id.parse().ok()?, inner }))
}

pub struct BundleItem {
    pub path: String,
    pub path_id: i64,
    preload: Range<usize>,
}

pub struct BundleTable {
    preload: Vec<i64>,
    pub items: Vec<BundleItem>,
}

impl BundleTable {
    pub fn objects(&self, item: &BundleItem) -> &[i64] {
        self.preload.get(item.preload.clone()).unwrap_or(&[])
    }

    fn parse(reader: &mut Reader) -> Option<Self> {
        read_text(reader)?;
        let count = read_len(reader, PRELOAD_SIZE)?;
        let preload = (0..count)
            .map(|_| {
                let file_id = reader.read_i32();
                let path_id = reader.read_i64();
                if file_id == 0 { path_id } else { 0 }
            })
            .collect();
        let count = read_len(reader, PRELOAD_SIZE)?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let path = read_text(reader)?;
            let (start, len) = (reader.read_i32(), reader.read_i32());
            let (file_id, path_id) = (reader.read_i32(), reader.read_i64());
            if file_id != 0 {
                continue;
            }
            let start = usize::try_from(start).ok()?;
            items.push(BundleItem { path, path_id, preload: start..start.checked_add(usize::try_from(len).ok()?)? });
        }
        Some(Self { preload, items })
    }
}

fn read_len(reader: &mut Reader, item_size: usize) -> Option<usize> {
    let count = usize::try_from(reader.read_i32()).ok()?;
    (count <= reader.data.len().saturating_sub(reader.pos) / item_size).then_some(count)
}

fn read_text(reader: &mut Reader) -> Option<String> {
    let len = read_len(reader, 1)?;
    let text = String::from_utf8_lossy(&reader.read_bytes(len)).into_owned();
    reader.align(4);
    Some(text)
}

fn pointers(value: Option<&UnityValue>, out: &mut Vec<i64>) {
    match value {
        Some(UnityValue::PPtr { file_id: 0, path_id }) if *path_id != 0 => out.push(*path_id),
        Some(UnityValue::Array(items)) => items.iter().for_each(|v| pointers(Some(v), out)),
        Some(UnityValue::Map(map)) => map.values().for_each(|v| pointers(Some(v), out)),
        _ => {}
    }
}

fn pointers_in(value: &UnityValue, field: &str) -> Vec<i64> {
    let mut out = Vec::new();
    pointers(value.get(field), &mut out);
    out
}

fn is_component(object: &ObjectReader) -> bool {
    object.serialized_type.as_ref().is_some_and(|t| t.nodes.iter().any(|n| n.m_Level == 1 && n.m_Name == "m_GameObject"))
}

impl Metadata {
    pub fn bundle_table(&self, entry: &MetadataFile) -> Option<BundleTable> {
        let bundle = entry.file.first_table_object(ASSET_BUNDLE)?;
        let fields = bundle.serialized_type.as_ref()?.nodes.iter().filter(|n| n.m_Level == 1).map(|n| n.m_Name.as_str());
        if !fields.take(3).eq(["m_Name", "m_PreloadTable", "m_Container"]) {
            return None;
        }
        let bytes = self.read_range(entry, bundle.byte_start as u64, bundle.byte_size as u64).ok()?;
        self.clear_cache();
        BundleTable::parse(&mut Reader { data: bytes.into(), pos: 0, endian: entry.file.endian, unity_version: entry.file.unity_version.clone() })
    }

    pub fn clear_cache(&self) {
        if let Source::Bundle(bundle) = &self.source {
            bundle.clear_cache();
        }
    }

    pub(crate) fn into_prefab(self, id: PrefabId) -> Result<Self, String> {
        let path_id = id.path_id;
        if let Some(inner) = id.inner {
            return self.into_scene_model(&inner, path_id);
        }
        let found = self.files.iter().find_map(|entry| {
            let table = self.bundle_table(entry)?;
            let item = table.items.iter().find(|item| item.path_id == path_id)?;
            let wanted: HashSet<i64> = table.objects(item).iter().copied().chain([path_id]).filter(|&id| id != 0).collect();
            let mut wanted: Vec<i64> = wanted.into_iter().collect();
            wanted.sort_unstable();
            let objects = entry.file.table_objects(wanted.into_iter());
            Some(MetadataFile { name: entry.name.clone(), file: entry.file.with_objects(Vec::new().into(), objects), node: entry.node })
        });
        let mut file = found.ok_or_else(|| format!("prefab {} not found", path_id))?;
        let kept = self.objects_under(&file, path_id);
        let is_kept: Vec<bool> = file.file.objects.iter().map(|o| kept.contains(&o.path_id) || !self.belongs_to_scene(&file, o)).collect();
        let mut is_kept = is_kept.into_iter();
        let mut objects = std::mem::take(&mut file.file.objects);
        objects.retain(|_| is_kept.next().unwrap_or(false));
        file.file = file.file.with_objects(Vec::new().into(), objects);
        Ok(Self { source: self.source, prefab: Some(path_id), files: vec![file] })
    }

    pub(crate) fn belongs_to_scene(&self, entry: &MetadataFile, object: &ObjectReader) -> bool {
        match object.class_id {
            GAME_OBJECT => true,
            114 => self.read_value(entry, object).is_some_and(|v| !pointers_in(&v, "m_GameObject").is_empty()),
            _ => is_component(object),
        }
    }

    pub fn objects_under(&self, entry: &MetadataFile, root: i64) -> HashSet<i64> {
        let object = |id: i64| entry.file.object_map.get(&id).map(|&i| &entry.file.objects[i]);
        let value = |id: i64| self.read_value(entry, object(id)?);
        let mut kept = HashSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !kept.insert(id) {
                continue;
            }
            let Some(game_object) = value(id) else { continue };
            for component in pointers_in(&game_object, "m_Component") {
                kept.insert(component);
                if !object(component).is_some_and(|o| TRANSFORMS.contains(&o.class_id)) {
                    continue;
                }
                let children = value(component).map(|t| pointers_in(&t, "m_Children")).unwrap_or_default();
                stack.extend(children.into_iter().filter_map(value).flat_map(|t| pointers_in(&t, "m_GameObject")));
            }
        }
        kept
    }

    pub(crate) fn into_assets(self) -> Result<AssetManager, String> {
        let mut manager = AssetManager::new();
        manager.prefab = self.prefab;
        for entry in &self.files {
            let mut data = Vec::new();
            let mut objects = Vec::with_capacity(entry.file.objects.len());
            for o in &entry.file.objects {
                crate::pressure::check()?;
                self.forget_before(entry, o.byte_start as u64);
                data.resize(data.len().next_multiple_of(OBJECT_ALIGN), 0);
                let byte_start = data.len();
                data.extend(self.read_range(entry, o.byte_start as u64, o.byte_size as u64)?);
                objects.push(ObjectReader { byte_start, serialized_type: o.serialized_type.clone(), ..*o });
            }
            manager.add_file(entry.name.clone(), entry.file.with_objects(ByteSource::from(data), objects));
        }
        self.clear_cache();
        if let Source::Bundle(bundle) = self.source {
            manager.streams.push(bundle.into());
        }
        Ok(manager)
    }
}

impl AssetManager {
    pub(crate) fn read_stream(&self, source: &str, offset: u64, size: u64) -> Option<Vec<u8>> {
        let name = source.rsplit(['/', '\\']).next()?;
        let (bundle, node) = self.streams.iter().find_map(|b| Some((b, b.nodes.iter().position(|n| n.name.eq_ignore_ascii_case(name))?)))?;
        let data = bundle.read_node_range(node, offset, size).ok().filter(|data| data.len() as u64 == size);
        bundle.clear_cache();
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefab_path_keeps_the_file_and_the_id() {
        let file = Path::new("dir/a#b.bundle");
        let split = |path: &Path| split_path(path).map(|(file, id)| (file, id.path_id, id.inner));
        assert_eq!(split(&path_of(file, -42)), Some((file.to_path_buf(), -42, None)));
        assert_eq!(split(&path_in(file, "level1", 7)), Some((file.to_path_buf(), 7, Some("level1".to_string()))));
        assert_eq!(split(file), None);
    }

    #[test]
    fn a_bundle_table_gives_the_objects_of_each_prefab() {
        let mut data = Vec::new();
        let text = |data: &mut Vec<u8>, text: &str| {
            data.extend((text.len() as i32).to_le_bytes());
            data.extend(text.bytes());
            data.resize(data.len().next_multiple_of(4), 0);
        };
        text(&mut data, "all");
        data.extend(3i32.to_le_bytes());
        for (file_id, path_id) in [(0i32, 10i64), (1, 11), (0, 12)] {
            data.extend(file_id.to_le_bytes());
            data.extend(path_id.to_le_bytes());
        }
        data.extend(2i32.to_le_bytes());
        for (path, start, len, path_id) in [("a.prefab", 0i32, 2i32, 10i64), ("bc.prefab", 2, 9, 12)] {
            text(&mut data, path);
            data.extend(start.to_le_bytes());
            data.extend(len.to_le_bytes());
            data.extend(0i32.to_le_bytes());
            data.extend(path_id.to_le_bytes());
        }
        let mut reader = Reader { data: data.into(), pos: 0, endian: crate::reader::Endian::Little, unity_version: Default::default() };
        let table = BundleTable::parse(&mut reader).unwrap();
        assert_eq!(table.items.iter().map(|i| (i.path.as_str(), i.path_id, table.objects(i))).collect::<Vec<_>>(), [("a.prefab", 10, &[10, 0][..]), ("bc.prefab", 12, &[])]);
    }
}
