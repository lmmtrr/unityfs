use crate::reader::{Reader, Endian};
use crate::unity_version::UnityVersion;
use crate::version_detect::{self, VersionOrigin};
use crate::objectreader::ObjectReader;

#[allow(non_snake_case)]
#[derive(Clone, Debug, serde::Serialize)]
pub struct TypeTreeNode {
    pub m_Version: i16,
    pub m_Level: i8,
    pub m_IsArray: bool,
    pub m_TypeStrOffset: u32,
    pub m_NameStrOffset: u32,
    pub m_ByteSize: i32,
    pub m_Index: i32,
    pub m_MetaFlag: i32,
    pub m_RefTypeHash: u64,
    pub m_Type: String,
    pub m_Name: String,
}

#[derive(Clone, Debug)]
pub struct SerializedType {
    pub class_id: i32,
    pub hash: [u8; 16],
    pub nodes: std::sync::Arc<[TypeTreeNode]>,
}

#[derive(Clone, Debug)]
pub struct FileIdentifier {
    pub guid: [u8; 16],
    pub type_: i32,
    pub path_name: String,
}

#[derive(Clone, Debug)]
pub struct RefType {
    pub class_name: String,
    pub namespace: String,
    pub assembly_name: String,
    pub nodes: std::sync::Arc<[TypeTreeNode]>,
}

pub const LARGE_OBJECT_COUNT: i32 = 1_000_000;

#[derive(Clone, Copy, Debug)]
pub struct ObjectTable {
    start: usize,
    stride: usize,
    count: usize,
    data_offset: usize,
}

pub struct SerializedFile {
    pub data: crate::reader::ByteSource,
    pub version: u32,
    pub endian: Endian,
    pub unity_version: UnityVersion,
    pub version_origin: VersionOrigin,
    pub target_platform: i32,
    pub enable_type_tree: bool,
    pub types: Vec<SerializedType>,
    pub objects: Vec<ObjectReader>,
    pub table: Option<ObjectTable>,
    pub externals: Vec<FileIdentifier>,
    pub object_map: std::collections::HashMap<i64, usize>,
    pub ref_types: Vec<RefType>,
    pub numbering: Option<std::sync::Arc<crate::player::Numbering>>,
}

impl SerializedFile {
    pub fn metadata_extent(head: &[u8]) -> Option<u64> {
        if head.len() < 20 {
            return None;
        }
        let be = |o: usize| u32::from_be_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]) as u64;
        let (metadata_size, file_size, version) = (be(0), be(4), be(8));
        if version == 0 || version > 100 {
            return None;
        }
        if version < 9 {
            return Some(file_size);
        }
        if version >= 22 {
            if head.len() < 24 {
                return None;
            }
            return Some(48 + be(20));
        }
        Some(20 + metadata_size)
    }

    pub fn read(reader: &mut Reader) -> Self {
        let _original_endian = reader.endian;
        reader.endian = Endian::Big;
        let metadata_size_base = reader.read_u32() as u64;
        let file_size_base = reader.read_u32() as u64;
        let version = reader.read_u32();
        let data_offset_base = reader.read_u32() as u64;
        let metadata_size = metadata_size_base;
        let file_size = file_size_base;
        let mut data_offset = data_offset_base;
        let endian;
        if version >= 9 {
            let endian_byte = reader.read_u8();
            endian = if endian_byte == 1 { Endian::Big } else { Endian::Little };
            reader.read_bytes(3);
            if version >= 22 {
                let _metadata_size = reader.read_u32() as u64;
                let _file_size = reader.read_i64() as u64;
                data_offset = reader.read_i64() as u64;
                let _unknown = reader.read_i64();
            }
        } else {
            let pos = (file_size as i64).saturating_sub(metadata_size as i64);
            reader.pos = pos.max(0) as usize;
            let endian_byte = reader.read_u8();
            endian = if endian_byte == 1 { Endian::Big } else { Endian::Little };
        }
        reader.endian = endian;
        let unity_version_str = if version >= 7 {
            let s = reader.read_string_null();
            s
        } else {
            String::new()
        };
        let head_pos = reader.pos;
        let _head_dump = reader.read_bytes(64);
        reader.pos = head_pos;
        let mut unity_version = unity_version_str.parse::<UnityVersion>().unwrap_or_default();
        let mut version_origin = VersionOrigin::File;
        if unity_version.is_empty() && !reader.unity_version.is_empty() {
            unity_version = reader.unity_version.clone();
        }
        let target_platform = if version >= 8 {
            reader.read_i32()
        } else { 0 };
        let enable_type_tree = if version >= 13 { reader.read_u8() != 0 } else { true };
        let type_count = reader.read_i32();
        let mut types = Vec::new();
        if type_count > 0 && type_count < 100_000 {
            for i in 0..type_count {
                if reader.pos >= reader.data.len() { break; }
                let (typ, _) = Self::read_type(reader, version, enable_type_tree, false);
                types.push(typ);
                if i % 100 == 0 || i == type_count - 1 {
                }
            }
        }
        if unity_version.is_empty() {
            let hashes: Vec<(i32, [u8; 16])> = types.iter().filter(|t| t.hash != [0; 16]).map(|t| (t.class_id, t.hash)).collect();
            (unity_version, version_origin) = if let Some(assumed) = version_detect::assumed_version() {
                (assumed, VersionOrigin::Assumed)
            } else if let Some(found) = version_detect::detect(&hashes, version) {
                (found.version, VersionOrigin::Detected)
            } else {
                (UnityVersion::guess_from_format(version), VersionOrigin::Guessed)
            };
        }
        reader.unity_version = unity_version.clone();
        let big_id_enabled = if version >= 7 && version < 14 { reader.read_i32() } else { 0 };
        let object_count = reader.read_i32();
        let mut objects = Vec::new();
        if object_count > 0 && object_count < LARGE_OBJECT_COUNT {
            let mut local_fallback_cache = std::collections::HashMap::new();
            for _ in 0..object_count {
                if reader.pos >= reader.data.len() { break; }
                objects.push(Self::read_object_inner(reader, version, big_id_enabled, &types, data_offset as usize, &mut local_fallback_cache));
            }
        }
        let table = Self::skip_large_table(reader, version, object_count, data_offset as usize);
        if version >= 11 {
            let script_count = Self::read_count(reader);
            for _ in 0..script_count {
                reader.read_i32();
                if version < 14 {
                    reader.read_i32();
                } else {
                    reader.align(4);
                    reader.read_i64();
                }
            }
        }
        let externals_count = Self::read_count(reader);
        let mut externals = Vec::with_capacity(externals_count);
        for _ in 0..externals_count {
            let mut guid = [0u8; 16];
            let mut type_ = 0;
            if version >= 6 {
                reader.read_string_null();
            }
            if version >= 5 {
                let bytes = reader.read_bytes(16);
                let copied = bytes.len().min(guid.len());
                guid[..copied].copy_from_slice(&bytes[..copied]);
                type_ = reader.read_i32();
            }
            let path_name = reader.read_string_null();
            externals.push(FileIdentifier {
                guid,
                type_,
                path_name,
            });
        }
        let mut ref_types = Vec::new();
        if version >= 20 {
            let ref_type_count = Self::read_count(reader);
            ref_types = Vec::with_capacity(ref_type_count);
            for _ in 0..ref_type_count {
                let (typ, ref_info) = Self::read_type(reader, version, enable_type_tree, true);
                if let Some((class_name, namespace, assembly_name)) = ref_info {
                    ref_types.push(RefType {
                        class_name,
                        namespace,
                        assembly_name,
                        nodes: typ.nodes,
                    });
                }
            }
        }
        if version >= 5 {
            let _user_info = reader.read_string_null();
        }
        let mut object_map = std::collections::HashMap::with_capacity(objects.len());
        for (idx, obj) in objects.iter().enumerate() {
            object_map.insert(obj.path_id, idx);
        }
        Self {
            data: reader.data.clone(),
            version,
            endian,
            unity_version,
            version_origin,
            target_platform,
            enable_type_tree,
            types,
            objects,
            table,
            externals,
            object_map,
            ref_types,
            numbering: None,
        }
    }

    fn skip_large_table(reader: &mut Reader, version: u32, object_count: i32, data_offset: usize) -> Option<ObjectTable> {
        if object_count < LARGE_OBJECT_COUNT || version < 17 {
            return None;
        }
        let stride = if version >= 22 { 24 } else { 20 };
        let start = reader.pos.next_multiple_of(4);
        let count = object_count as usize;
        let end = start.checked_add(count.checked_mul(stride)?).filter(|&end| end <= reader.data.len())?;
        reader.pos = end;
        Some(ObjectTable { start, stride, count, data_offset })
    }

    fn table_object(&self, table: &ObjectTable, index: usize, fallback: &mut std::collections::HashMap<i32, std::sync::Arc<[TypeTreeNode]>>) -> ObjectReader {
        let mut reader = Reader { data: self.data.clone(), pos: table.start + index * table.stride, endian: self.endian, unity_version: self.unity_version.clone() };
        Self::read_object_inner(&mut reader, self.version, 0, &self.types, table.data_offset, fallback)
    }

    fn table_int<const N: usize>(&self, at: usize) -> [u8; N] {
        let mut bytes: [u8; N] = self.data[at..at + N].try_into().unwrap();
        if self.endian == Endian::Big {
            bytes.reverse();
        }
        bytes
    }

    fn find_in_table(&self, path_id: i64) -> Option<(&ObjectTable, usize)> {
        let table = self.table.as_ref()?;
        let id_at = |i: usize| i64::from_le_bytes(self.table_int(table.start + i * table.stride));
        let (mut low, mut high) = (0, table.count);
        while low < high {
            let middle = low + (high - low) / 2;
            if id_at(middle) < path_id { low = middle + 1 } else { high = middle }
        }
        (low < table.count && id_at(low) == path_id).then_some((table, low))
    }

    pub fn table_class(&self, path_id: i64) -> Option<i32> {
        let (table, index) = self.find_in_table(path_id)?;
        let type_index = i32::from_le_bytes(self.table_int(table.start + (index + 1) * table.stride - 4));
        self.types.get(usize::try_from(type_index).ok()?).map(|t| t.class_id)
    }

    pub fn table_objects(&self, path_ids: impl Iterator<Item = i64>) -> Vec<ObjectReader> {
        let mut fallback = std::collections::HashMap::new();
        path_ids
            .filter_map(|id| {
                let (table, index) = self.find_in_table(id)?;
                Some(self.table_object(table, index, &mut fallback))
            })
            .collect()
    }

    pub fn first_table_object(&self, class_id: i32) -> Option<ObjectReader> {
        let table = self.table.as_ref()?;
        let type_at = |i: usize| i32::from_le_bytes(self.table_int(table.start + (i + 1) * table.stride - 4));
        let wanted: Vec<bool> = self.types.iter().map(|t| t.class_id == class_id).collect();
        let index = (0..table.count).find(|&i| usize::try_from(type_at(i)).ok().and_then(|t| wanted.get(t)).is_some_and(|w| *w))?;
        Some(self.table_object(table, index, &mut Default::default()))
    }

    pub(crate) fn with_objects(&self, data: crate::reader::ByteSource, objects: Vec<ObjectReader>) -> Self {
        let object_map = objects.iter().enumerate().map(|(i, o)| (o.path_id, i)).collect();
        Self {
            data,
            version: self.version,
            endian: self.endian,
            unity_version: self.unity_version.clone(),
            version_origin: self.version_origin,
            target_platform: self.target_platform,
            enable_type_tree: self.enable_type_tree,
            types: self.types.clone(),
            objects,
            table: None,
            externals: self.externals.clone(),
            object_map,
            ref_types: self.ref_types.clone(),
            numbering: self.numbering.clone(),
        }
    }

    pub(crate) fn numbered(&self, mut value: crate::value::UnityValue) -> crate::value::UnityValue {
        if let Some(numbering) = &self.numbering {
            numbering.apply(&mut value);
        }
        value
    }

    fn read_count(reader: &mut Reader) -> usize {
        let count = reader.read_i32();
        let remaining = reader.data.len().saturating_sub(reader.pos);
        usize::try_from(count).ok().filter(|&n| n <= remaining).unwrap_or(0)
    }

    pub(crate) fn read_type(reader: &mut Reader, version: u32, enable_type_tree: bool, is_ref_type: bool) -> (SerializedType, Option<(String, String, String)>) {
        let class_id = reader.read_i32();
        if version >= 16 {
            reader.read_u8();
        }
        let mut script_type_index = -1i16;
        let mut hash = [0u8; 16];
        if version >= 17 {
            script_type_index = reader.read_i16();
        }
        if version >= 13 {
            if (is_ref_type && script_type_index >= 0) || (version < 16 && class_id < 0) || (version >= 16 && class_id == 114) {
                reader.read_bytes(16);
            }
            hash = reader.read_bytes(16).try_into().unwrap_or_default();
        }
        let mut nodes = Vec::new();
        let mut ref_type_info = None;
        if enable_type_tree {
            nodes = if version >= 12 || version == 10 {
                Self::read_type_tree_blob(reader, version)
            } else {
                Self::read_type_tree_recursive(reader, version, 0)
            };
            if version >= 21 {
                if is_ref_type {
                    let class_name = reader.read_string_null();
                    let namespace = reader.read_string_null();
                    let assembly_name = reader.read_string_null();
                    ref_type_info = Some((class_name, namespace, assembly_name));
                } else {
                    let count = Self::read_count(reader);
                    for _ in 0..count { reader.read_i32(); }
                }
            }
        }
        (SerializedType { class_id, hash, nodes: nodes.into() }, ref_type_info)
    }

    fn read_type_tree_recursive(reader: &mut Reader, version: u32, level: i8) -> Vec<TypeTreeNode> {
        let mut type_tree = Vec::new();
        let m_type = reader.read_string_null();
        let m_name = reader.read_string_null();
        let m_byte_size = reader.read_i32();
        if version == 2 {
            reader.read_i32();
        }
        let m_index = if version != 3 { reader.read_i32() } else { 0 };
        let m_is_array = reader.read_i32() != 0;
        let m_version = reader.read_i32() as i16;
        let m_meta_flag = if version != 3 { reader.read_i32() } else { 0 };
        type_tree.push(TypeTreeNode {
            m_Version: m_version,
            m_Level: level,
            m_IsArray: m_is_array,
            m_TypeStrOffset: 0,
            m_NameStrOffset: 0,
            m_ByteSize: m_byte_size,
            m_Index: m_index,
            m_MetaFlag: m_meta_flag,
            m_RefTypeHash: 0,
            m_Type: m_type,
            m_Name: m_name,
        });
        let num_fields = reader.read_u32();
        if level == i8::MAX || num_fields as usize > reader.data.len().saturating_sub(reader.pos) {
            return type_tree;
        }
        for _ in 0..num_fields {
            type_tree.extend(Self::read_type_tree_recursive(reader, version, level + 1));
        }
        type_tree
    }

    fn read_type_tree_blob(reader: &mut Reader, version: u32) -> Vec<TypeTreeNode> {
        let node_count = reader.read_i32();
        let string_buffer_size = reader.read_i32();
        if node_count <= 0 || node_count > 100_000 { return Vec::new(); }
        let node_struct_size = if version >= 19 { 32 } else { 24 };
        let nodes_size = node_count as usize * node_struct_size;
        if nodes_size > reader.data.len().saturating_sub(reader.pos) { return Vec::new(); }
        let base_pos = reader.pos + nodes_size;
        let mut raw_nodes = Vec::with_capacity(node_count as usize);
        for _ in 0..node_count {
            raw_nodes.push(Self::read_type_tree_node(reader, version));
        }
        reader.pos = base_pos;
        let string_buffer = reader.read_bytes(string_buffer_size as usize);
        raw_nodes.into_iter().map(|raw| {
            TypeTreeNode {
                m_Version: raw.version,
                m_Level: raw.level,
                m_IsArray: raw.is_array,
                m_TypeStrOffset: raw.type_offset,
                m_NameStrOffset: raw.name_offset,
                m_ByteSize: raw.byte_size,
                m_Index: raw.index,
                m_MetaFlag: raw.meta_flag,
                m_RefTypeHash: raw.ref_hash,
                m_Type: Self::get_string(&string_buffer, raw.type_offset),
                m_Name: Self::get_string(&string_buffer, raw.name_offset),
            }
        }).collect()
    }

    fn read_type_tree_node(reader: &mut Reader, version: u32) -> RawTypeTreeNode {
        if version >= 19 {
            let v = reader.read_u16();
            let l = reader.read_i8();
            let a = reader.read_u8() != 0;
            let to = reader.read_u32();
            let no = reader.read_u32();
            let bs = reader.read_i32();
            let idx = reader.read_i32();
            let mf = reader.read_i32();
            let rh = reader.read_u64();
            RawTypeTreeNode {
                version: v as i16, level: l, is_array: a, type_offset: to, name_offset: no,
                byte_size: bs, index: idx, meta_flag: mf, ref_hash: rh
            }
        } else {
            let v = reader.read_i16();
            let l = reader.read_i8();
            let a = reader.read_u8() != 0;
            let to = reader.read_u32();
            let no = reader.read_u32();
            let bs = reader.read_i32();
            let idx = reader.read_i32();
            let mf = reader.read_i32();
            RawTypeTreeNode {
                version: v, level: l, is_array: a, type_offset: to, name_offset: no,
                byte_size: bs, index: idx, meta_flag: mf, ref_hash: 0
            }
        }
    }

    fn get_string(buffer: &[u8], offset: u32) -> String {
        if offset & 0x80000000 != 0 {
            let id = offset & 0x7FFFFFFF;
            match crate::common_string::get_common_string(id) {
                Some(s) => s.to_string(),
                None => format!("CommonString_{}", id),
            }
        } else {
            let start = (offset as usize).min(buffer.len());
            let mut end = start;
            while end < buffer.len() && buffer[end] != 0 {
                end += 1;
            }
            String::from_utf8_lossy(&buffer[start..end.min(buffer.len())]).into_owned()
        }
    }

    fn read_object_inner(
        reader: &mut Reader,
        version: u32,
        big_id_enabled: i32,
        types: &[SerializedType],
        data_offset: usize,
        local_fallback_cache: &mut std::collections::HashMap<i32, std::sync::Arc<[TypeTreeNode]>>,
    ) -> ObjectReader {
        let path_id = if big_id_enabled != 0 {
            reader.read_i64()
        } else if version < 14 {
            reader.read_i32() as i64
        } else {
            reader.align(4);
            reader.read_i64()
        };
        let byte_start = if version >= 22 {
            reader.read_u64() as usize
        } else {
            reader.read_u32() as usize
        }.saturating_add(data_offset);
        let byte_size = reader.read_u32() as usize;
        let type_id = reader.read_i32();
        let (class_id, mut nodes) = if version < 16 {
            let class_id = reader.read_u16() as i32;
            let embedded = types.iter().find(|t| t.class_id == type_id).map(|t| t.nodes.clone());
            (class_id, embedded.unwrap_or_else(|| std::sync::Arc::from(Vec::new())))
        } else {
            match types.get(type_id as usize) {
                Some(typ) => (typ.class_id, typ.nodes.clone()),
                None => (-1, std::sync::Arc::from(Vec::new())),
            }
        };
        if nodes.is_empty() {
            if let Some(cached_nodes) = local_fallback_cache.get(&class_id) {
                nodes = cached_nodes.clone();
            } else {
                let mut raw_nodes = crate::fallback_typetree::get_fallback_nodes(class_id, &reader.unity_version);
                if class_id == 43 && reader.unity_version < (2019, 1) {
                    let mut filtered = Vec::new();
                    let mut skip_until_level_1 = false;
                    for node in raw_nodes.iter() {
                        if skip_until_level_1 {
                            if node.m_Level == 1 {
                                skip_until_level_1 = false;
                            } else {
                                continue;
                            }
                        }
                        if node.m_Level == 1 && (node.m_Name == "m_BonesAABB" || node.m_Name == "m_VariableBoneCountWeights") {
                            skip_until_level_1 = true;
                            continue;
                        }
                        filtered.push(node.clone());
                    }
                    raw_nodes = filtered.into();
                }
                nodes = raw_nodes;
                local_fallback_cache.insert(class_id, nodes.clone());
            }
        }
        if version < 11 {
            reader.read_u16();
        }
        if version >= 11 && version < 17 {
            reader.read_i16();
        }
        if version == 15 || version == 16 {
            reader.read_i8();
        }
        let mut obj = ObjectReader::new(path_id, class_id, byte_start, byte_size, None, version);
        obj.serialized_type = Some(SerializedType { class_id, hash: [0; 16], nodes });
        obj
    }
}

struct RawTypeTreeNode {
    version: i16,
    level: i8,
    is_array: bool,
    type_offset: u32,
    name_offset: u32,
    byte_size: i32,
    index: i32,
    meta_flag: i32,
    ref_hash: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(type_count: i32, node_count: i32, object_count: i32) -> SerializedFile {
        let mut data = Vec::new();
        for value in [0u32, 0, 17, 0] {
            data.extend(value.to_be_bytes());
        }
        data.extend([1, 0, 0, 0]);
        data.extend(b"2019.4.0f1\0");
        data.extend(19i32.to_be_bytes());
        data.push(1);
        data.extend(type_count.to_be_bytes());
        if type_count > 0 {
            data.extend(49i32.to_be_bytes());
            data.extend([0; 19]);
            data.extend(node_count.to_be_bytes());
            data.extend(0i32.to_be_bytes());
        }
        data.extend(object_count.to_be_bytes());
        SerializedFile::read(&mut Reader::new(data, UnityVersion::default()))
    }

    #[test]
    fn counts_past_the_end_are_ignored() {
        assert!(read(0, 0, 999_999).objects.is_empty());
        let file = read(99_999, 100_000, 0);
        assert_eq!(file.types.len(), 2);
        assert!(file.types.iter().all(|t| t.nodes.is_empty()));
    }

    #[test]
    fn a_large_object_table_is_searched_without_expanding_it() {
        let count = LARGE_OBJECT_COUNT;
        let mut data = Vec::new();
        for value in [0u32, 0, 22, 0] {
            data.extend(value.to_be_bytes());
        }
        data.extend([0; 4]);
        data.extend([0; 12]);
        data.extend(1000i64.to_be_bytes());
        data.extend([0; 8]);
        data.extend(b"2022.3.0f1\0");
        data.extend(19i32.to_le_bytes());
        data.push(0);
        data.extend(2i32.to_le_bytes());
        for class_id in [4i32, 1] {
            data.extend(class_id.to_le_bytes());
            data.extend([0; 19]);
        }
        data.extend(count.to_le_bytes());
        data.resize(data.len().next_multiple_of(4), 0);
        for i in 0..count {
            data.extend((i64::from(i) * 2 - 10).to_le_bytes());
            data.extend((i as u64 * 8).to_le_bytes());
            data.extend(8u32.to_le_bytes());
            data.extend(i32::from(i == 7).to_le_bytes());
        }
        data.extend([0; 16]);
        let file = SerializedFile::read(&mut Reader::new(data, UnityVersion::default()));
        assert!(file.objects.is_empty());
        assert_eq!((file.table_class(4), file.table_class(-10), file.table_class(3)), (Some(1), Some(4), None));
        let found = file.table_objects([4, 5].into_iter());
        assert_eq!(found.iter().map(|o| (o.path_id, o.class_id, o.byte_start, o.byte_size)).collect::<Vec<_>>(), [(4, 1, 1056, 8)]);
        assert_eq!(file.first_table_object(1).map(|o| o.path_id), Some(4));
    }
}
