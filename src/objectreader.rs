use crate::reader::Reader;
use crate::serializedfile::{SerializedType, TypeTreeNode};
use crate::typetree::TypeTreeReader;
use crate::value::UnityValue;

pub struct ObjectReader {
    pub path_id: i64,
    pub class_id: i32,
    pub byte_start: usize,
    pub byte_size: usize,
    pub serialized_type: Option<SerializedType>,
    pub version: u32,
}

impl ObjectReader {
    pub fn new(
        path_id: i64,
        class_id: i32,
        byte_start: usize,
        byte_size: usize,
        serialized_type: Option<SerializedType>,
        version: u32,
    ) -> Self {
        Self {
            path_id,
            class_id,
            byte_start,
            byte_size,
            serialized_type,
            version,
        }
    }

    pub fn read_typetree(&self, reader: &mut Reader, ref_types: &[crate::serializedfile::RefType]) -> Result<UnityValue, String> {
        self.read_typetree_skipping(reader, ref_types, &[])
    }

    pub fn read_typetree_skipping(&self, reader: &mut Reader, ref_types: &[crate::serializedfile::RefType], skip: &[&str]) -> Result<UnityValue, String> {
        self.read_typetree_with(reader, ref_types, skip, &[])
    }

    pub fn read_typetree_with(&self, reader: &mut Reader, ref_types: &[crate::serializedfile::RefType], skip: &[&str], packed: &[&str]) -> Result<UnityValue, String> {
        let nodes = match &self.serialized_type {
            Some(t) if !t.nodes.is_empty() => &t.nodes,
            _ => return Err(format!("No TypeTree nodes found for class_id {}", self.class_id)),
        };
        self.read_nodes_with(reader, ref_types, nodes, skip, packed)
    }

    pub fn read_nodes_with(&self, reader: &mut Reader, ref_types: &[crate::serializedfile::RefType], nodes: &[TypeTreeNode], skip: &[&str], packed: &[&str]) -> Result<UnityValue, String> {
        let mut obj_reader = reader.absolute_reader(self.byte_start, self.byte_size);
        let obj_end = self.byte_start.saturating_add(self.byte_size).min(obj_reader.data.len());
        let mut tt_reader = TypeTreeReader::new(&mut obj_reader, obj_end, ref_types, self.class_id);
        tt_reader.skip = skip;
        tt_reader.packed = packed;
        Ok(tt_reader.read(nodes))
    }

    pub fn type_name(&self) -> &str {
        if let Some(ref t) = self.serialized_type {
            if let Some(node) = t.nodes.first() {
                return &node.m_Type;
            }
        }
        match self.class_id {
            1 => "GameObject",
            4 => "Transform",
            21 => "Material",
            23 => "MeshRenderer",
            28 => "Texture2D",
            33 => "MeshFilter",
            43 => "Mesh",
            48 => "Shader",
            49 => "TextAsset",
            83 => "AudioClip",
            89 => "Cubemap",
            90 => "Avatar",
            95 => "Animator",
            114 => "MonoBehaviour",
            115 => "MonoScript",
            117 => "Texture3D",
            137 => "SkinnedMeshRenderer",
            187 => "Texture2DArray",
            188 => "CubemapArray",
            213 => "Sprite",
            _ => "Unknown",
        }
    }

    pub fn read_name(&self, reader: &mut Reader, ref_types: &[crate::serializedfile::RefType]) -> Option<String> {
        if let Ok(value) = self.read_typetree(reader, ref_types) {
            if let Some(name_val) = value.get("m_Name") {
                if let Some(name) = name_val.as_str() {
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unity_version::UnityVersion;

    fn node(level: i8, kind: &str, name: &str) -> TypeTreeNode {
        TypeTreeNode {
            m_Version: 1,
            m_Level: level,
            m_IsArray: kind == "Array",
            m_TypeStrOffset: 0,
            m_NameStrOffset: 0,
            m_ByteSize: -1,
            m_Index: 0,
            m_MetaFlag: 0,
            m_RefTypeHash: 0,
            m_Type: kind.to_string(),
            m_Name: name.to_string(),
        }
    }

    #[test]
    fn declared_object_size_is_limited_to_the_data() {
        let nodes = [node(0, "Thing", "Base"), node(1, "vector", "m_Items"), node(2, "Array", "Array"), node(3, "int", "size"), node(3, "Empty", "data")];
        assert!(matches!(read(&nodes, u32::MAX as usize, 2_000_000_000), UnityValue::Null));
    }

    #[test]
    fn array_without_an_element_type_is_null() {
        let nodes = [node(0, "Thing", "Base"), node(1, "vector", "m_Items"), node(2, "Array", "Array"), node(3, "int", "size")];
        for len in 2..=4 {
            assert!(matches!(read(&nodes[..len], 8, 2), UnityValue::Null | UnityValue::Map(_)));
        }
    }

    fn read(nodes: &[TypeTreeNode], byte_size: usize, count: i32) -> UnityValue {
        let typ = SerializedType { class_id: 1000, hash: [0; 16], nodes: nodes.into() };
        let object = ObjectReader::new(1, 1000, 0, byte_size, Some(typ), 17);
        let mut data = count.to_be_bytes().to_vec();
        data.extend([0; 4]);
        let value = object.read_typetree(&mut Reader::new(data, UnityVersion::default()), &[]).unwrap();
        value.get("m_Items").cloned().unwrap()
    }
}
