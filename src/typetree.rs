use std::collections::BTreeMap;
use crate::reader::Reader;
use crate::value::UnityValue;
use crate::serializedfile::TypeTreeNode;

pub struct TypeTreeReader<'a> {
    pub reader: &'a mut Reader,
    pub obj_end: usize,
    pub ref_types: &'a [crate::serializedfile::RefType],
    pub class_id: i32,
    pub skip: &'a [&'a str],
    pub packed: &'a [&'a str],
}

#[derive(Clone, Copy)]
enum Prim {
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl Prim {
    fn of(type_name: &str) -> Option<(Prim, usize)> {
        Some(match type_name {
            "bool" => (Prim::Bool, 1),
            "SInt8" => (Prim::I8, 1),
            "UInt8" | "char" => (Prim::U8, 1),
            "SInt16" | "short" => (Prim::I16, 2),
            "UInt16" | "unsigned short" => (Prim::U16, 2),
            "int" | "SInt32" => (Prim::I32, 4),
            "unsigned int" | "UInt32" | "Type*" => (Prim::U32, 4),
            "long long" | "SInt64" => (Prim::I64, 8),
            "unsigned long long" | "UInt64" | "FileSize" => (Prim::U64, 8),
            "float" => (Prim::F32, 4),
            "double" => (Prim::F64, 8),
            _ => return None,
        })
    }
}

enum Plan {
    Prim(Prim),
    Map(Vec<(String, Plan)>),
}

const PLAN_MIN_ELEMENTS: i32 = 16;

fn should_ignore_field(name: &str) -> bool {
    name == "m_BakedConvexCollisionMesh" || name == "m_BakedTriangleCollisionMesh" || name == "m_VariableBoneCountWeights"
}

impl<'a> TypeTreeReader<'a> {
    pub fn new(reader: &'a mut Reader, obj_end: usize, ref_types: &'a [crate::serializedfile::RefType], class_id: i32) -> Self {
        Self { reader, obj_end, ref_types, class_id, skip: &[], packed: &[] }
    }

    pub fn read(&mut self, nodes: &[TypeTreeNode]) -> UnityValue {
        if nodes.is_empty() {
            return UnityValue::Null;
        }
        let mut index = 0;
        self.read_node(nodes, &mut index)
    }

    fn read_node(&mut self, nodes: &[TypeTreeNode], index: &mut usize) -> UnityValue {
        if self.reader.pos >= self.obj_end {
            let end = self.get_node_end(nodes, *index);
            *index = end - 1;
            return UnityValue::Null;
        }
        let node = &nodes[*index];
        if should_ignore_field(node.m_Name.as_str()) || self.skip.contains(&node.m_Name.as_str()) {
            self.skip_node(nodes, index);
            return UnityValue::Null;
        }
        let align = (node.m_MetaFlag & 0x4000) != 0;
        let res = match node.m_Type.as_str() {
            "bool" => UnityValue::Boolean(self.reader.read_u8() != 0),
            "SInt8" => UnityValue::Int8(self.reader.read_i8()),
            "UInt8" | "char" => UnityValue::UInt8(self.reader.read_u8()),
            "SInt16" | "short" => UnityValue::Int16(self.reader.read_i16()),
            "UInt16" | "unsigned short" => UnityValue::UInt16(self.reader.read_u16()),
            "int" | "SInt32" => UnityValue::Int32(self.reader.read_i32()),
            "unsigned int" | "UInt32" | "Type*" => UnityValue::UInt32(self.reader.read_u32()),
            "long long" | "SInt64" => UnityValue::Int64(self.reader.read_i64()),
            "unsigned long long" | "UInt64" | "FileSize" => UnityValue::UInt64(self.reader.read_u64()),
            "float" => UnityValue::Float(self.reader.read_f32()),
            "double" => UnityValue::Double(self.reader.read_f64()),
            "ReferencedObject" => self.read_referenced_object(nodes, index),
            "string" => {
                *index = self.get_node_end(nodes, *index) - 1;
                let bytes = self.read_string_bytes();
                if self.class_id == 49 && node.m_Name == "m_Script" {
                    UnityValue::Bytes(bytes)
                } else {
                    UnityValue::String(String::from_utf8_lossy(&bytes).into_owned())
                }
            },
            "TypelessData" => {
                let start = self.reader.pos;
                let size = self.reader.read_i32();
                if size >= 0 && (size as usize) <= self.obj_end.saturating_sub(self.reader.pos) {
                    let bytes = if size > 0 {
                        self.reader.read_bytes(size as usize)
                    } else {
                        Vec::new()
                    };
                    *index = self.get_node_end(nodes, *index) - 1;
                    UnityValue::Bytes(bytes)
                } else {
                    self.reader.pos = start;
                    self.read_class(nodes, index)
                }
            },
            "StreamingInfo" => {
                let end = self.get_node_end(nodes, *index);
                let is_32bit = streaming_offset_is_32bit(nodes, *index);
                let (offset, size, path) = if is_32bit {
                    let offset = self.reader.read_u32() as u64;
                    let size = self.reader.read_u32();
                    let path = self.reader.read_string();
                    (offset, size, path)
                } else {
                    let offset = self.reader.read_u64();
                    let size = self.reader.read_u32();
                    let path = self.reader.read_string();
                    (offset, size, path)
                };
                *index = end - 1;
                let mut map = BTreeMap::new();
                map.insert("offset".to_string(), UnityValue::UInt64(offset));
                map.insert("size".to_string(), UnityValue::UInt32(size));
                map.insert("path".to_string(), UnityValue::String(path));
                UnityValue::Map(map)
            },
            _ => {
                if ((self.class_id == 83 && node.m_Name == "m_AudioData") || (self.class_id == 128 && node.m_Name == "m_FontData") || (self.class_id == 152 && node.m_Name == "m_MovieData")) && *index + 1 < nodes.len() && nodes[*index + 1].m_Type == "Array" {
                    self.read_byte_vector(nodes, index)
                } else if *index + 1 < nodes.len() && nodes[*index + 1].m_Type == "Array" {
                    self.read_array(nodes, index)
                } else if node.m_Type.starts_with("PPtr<") {
                    self.read_pptr(nodes, index)
                } else {
                    self.read_class(nodes, index)
                }
            }
        };
        if align {
            self.reader.align(4);
        }
        res
    }

    fn skip_sized(&mut self) {
        let len = self.reader.read_i32();
        let remaining = self.obj_end.saturating_sub(self.reader.pos);
        self.reader.pos = if len < 0 || len as usize > remaining { self.obj_end.min(self.reader.data.len()) } else { self.reader.pos + len as usize };
    }

    fn read_string_bytes(&mut self) -> Vec<u8> {
        let len = self.reader.read_i32();
        let remaining = self.obj_end.saturating_sub(self.reader.pos);
        if len < 0 || len as usize > remaining {
            self.reader.pos = self.obj_end.min(self.reader.data.len());
            return Vec::new();
        }
        let bytes = self.reader.read_bytes(len as usize);
        self.reader.align(4);
        bytes
    }

    fn read_byte_vector(&mut self, nodes: &[TypeTreeNode], index: &mut usize) -> UnityValue {
        *index = self.get_node_end(nodes, *index) - 1;
        let size = self.reader.read_i32().max(0) as usize;
        let remaining = self.obj_end.saturating_sub(self.reader.pos);
        if size <= remaining {
            return UnityValue::Bytes(self.reader.read_bytes(size));
        }
        let mut map = BTreeMap::new();
        map.insert("m_Size".to_string(), UnityValue::UInt32(size as u32));
        if remaining >= 4 {
            map.insert("m_Offset".to_string(), UnityValue::UInt32(self.reader.read_u32()));
        }
        UnityValue::Map(map)
    }

    fn read_array(&mut self, nodes: &[TypeTreeNode], index: &mut usize) -> UnityValue {
        let container_index = *index;
        let array_node_index = container_index + 1;
        let end = self.get_node_end(nodes, container_index);
        let align_array = (nodes[array_node_index].m_MetaFlag & 0x4000) != 0;
        *index += 2;
        let size = self.reader.read_i32();
        let byte_element = nodes.get(array_node_index + 2).is_some_and(|e| matches!(e.m_Type.as_str(), "UInt8" | "SInt8" | "char")) && array_node_index + 3 == end;
        if matches!(self.class_id, 48 | 114) && byte_element {
            *index = end - 1;
            if size < 0 || size as usize > self.obj_end.saturating_sub(self.reader.pos) {
                self.reader.pos = self.obj_end.min(self.reader.data.len());
                return UnityValue::Null;
            }
            let bytes = self.reader.read_bytes(size as usize);
            if align_array {
                self.reader.align(4);
            }
            return UnityValue::Bytes(bytes);
        }
        if size < 0 || size as usize > self.obj_end.saturating_sub(self.reader.pos) {
            *index = end - 1;
            self.reader.pos = self.obj_end.min(self.reader.data.len());
            return UnityValue::Null;
        }
        *index += 1;
        let element_node_start = *index;
        if element_node_start >= end {
            *index = end - 1;
            self.reader.pos = self.obj_end.min(self.reader.data.len());
            return UnityValue::Null;
        }
        if nodes[element_node_start].m_Type == "string" && size > 0 {
            let peek_pos = self.reader.pos;
            if peek_pos + 4 <= self.reader.data.len() {
                let first_str_len = self.reader.read_i32();
                self.reader.pos = peek_pos;
                let remaining_obj_bytes = self.obj_end.saturating_sub(peek_pos);
                if first_str_len < 0 || (first_str_len as usize + 4) > remaining_obj_bytes {
                    let bytes = self.reader.read_bytes(size as usize);
                    let s = String::from_utf8_lossy(&bytes).into_owned();
                    if align_array {
                        self.reader.align(4);
                    }
                    *index = end - 1;
                    return UnityValue::Array(vec![UnityValue::String(s)]);
                }
            }
        }
        if self.packed.contains(&nodes[container_index].m_Name.as_str())
            && let Some((plan, element_size)) = self.plan(nodes, element_node_start)
            && element_size * size as usize <= self.obj_end.saturating_sub(self.reader.pos)
        {
            let mut leaves = Vec::new();
            if Self::word_leaves(&plan, "", &mut leaves) {
                let mut data = Vec::with_capacity(size as usize * leaves.len() * 4);
                for _ in 0..size {
                    for (_, kind) in &leaves {
                        let word = match kind {
                            b'f' => self.reader.read_f32().to_bits(),
                            b'i' => self.reader.read_i32() as u32,
                            _ => self.reader.read_u32(),
                        };
                        data.extend_from_slice(&word.to_le_bytes());
                    }
                }
                *index = end - 1;
                if align_array {
                    self.reader.align(4);
                }
                let mut map = BTreeMap::new();
                map.insert("$fields".to_string(), UnityValue::Array(leaves.iter().map(|(name, _)| UnityValue::String(name.clone())).collect()));
                map.insert("$kinds".to_string(), UnityValue::String(leaves.iter().map(|(_, kind)| *kind as char).collect()));
                map.insert("$data".to_string(), UnityValue::Bytes(data));
                return UnityValue::Map(map);
            }
        }
        let mut arr = Vec::with_capacity(size.min(1_000_000) as usize);
        if size >= PLAN_MIN_ELEMENTS
            && let Some((plan, element_size)) = self.plan(nodes, element_node_start)
            && element_size * size as usize <= self.obj_end.saturating_sub(self.reader.pos)
        {
            for _ in 0..size {
                arr.push(self.read_plan(&plan));
            }
            *index = end - 1;
            if align_array {
                self.reader.align(4);
            }
            return UnityValue::Array(arr);
        }
        for _ in 0..size {
            if self.reader.pos >= self.obj_end {
                break;
            }
            let mut element_index = element_node_start;
            arr.push(self.read_node(nodes, &mut element_index));
        }
        *index = end - 1;
        if align_array {
            self.reader.align(4);
        }
        UnityValue::Array(arr)
    }

    fn plan(&self, nodes: &[TypeTreeNode], start: usize) -> Option<(Plan, usize)> {
        let node = &nodes[start];
        let name = node.m_Name.as_str();
        if (node.m_MetaFlag & 0x4000) != 0 || should_ignore_field(name) || self.skip.contains(&name) || name == "m_StreamData" {
            return None;
        }
        let end = self.get_node_end(nodes, start);
        if end == start + 1 {
            return Prim::of(&node.m_Type).map(|(p, size)| (Plan::Prim(p), size));
        }
        if Prim::of(&node.m_Type).is_some()
            || matches!(node.m_Type.as_str(), "string" | "TypelessData" | "StreamingInfo" | "ReferencedObject")
            || node.m_Type.starts_with("PPtr<")
            || nodes[start + 1].m_Type == "Array"
        {
            return None;
        }
        let mut fields = Vec::new();
        let mut size = 0;
        let mut i = start + 1;
        while i < end {
            let (plan, field_size) = self.plan(nodes, i)?;
            fields.push((nodes[i].m_Name.clone(), plan));
            size += field_size;
            i = self.get_node_end(nodes, i);
        }
        Some((Plan::Map(fields), size))
    }

    fn word_leaves(plan: &Plan, prefix: &str, out: &mut Vec<(String, u8)>) -> bool {
        match plan {
            Plan::Prim(Prim::F32) => out.push((prefix.to_string(), b'f')),
            Plan::Prim(Prim::I32) => out.push((prefix.to_string(), b'i')),
            Plan::Prim(Prim::U32) => out.push((prefix.to_string(), b'u')),
            Plan::Prim(_) => return false,
            Plan::Map(fields) => {
                for (name, field) in fields {
                    let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
                    if !Self::word_leaves(field, &path, out) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn read_plan(&mut self, plan: &Plan) -> UnityValue {
        match plan {
            Plan::Prim(p) => match p {
                Prim::Bool => UnityValue::Boolean(self.reader.read_u8() != 0),
                Prim::I8 => UnityValue::Int8(self.reader.read_i8()),
                Prim::U8 => UnityValue::UInt8(self.reader.read_u8()),
                Prim::I16 => UnityValue::Int16(self.reader.read_i16()),
                Prim::U16 => UnityValue::UInt16(self.reader.read_u16()),
                Prim::I32 => UnityValue::Int32(self.reader.read_i32()),
                Prim::U32 => UnityValue::UInt32(self.reader.read_u32()),
                Prim::I64 => UnityValue::Int64(self.reader.read_i64()),
                Prim::U64 => UnityValue::UInt64(self.reader.read_u64()),
                Prim::F32 => UnityValue::Float(self.reader.read_f32()),
                Prim::F64 => UnityValue::Double(self.reader.read_f64()),
            },
            Plan::Map(fields) => {
                let mut map = BTreeMap::new();
                for (name, field) in fields {
                    map.insert(name.clone(), self.read_plan(field));
                }
                UnityValue::Map(map)
            }
        }
    }

    fn read_pptr(&mut self, nodes: &[TypeTreeNode], index: &mut usize) -> UnityValue {
        let container_index = *index;
        let end = self.get_node_end(nodes, container_index);
        let mut map = BTreeMap::new();
        *index += 1;
        while *index < end {
            if self.reader.pos >= self.obj_end {
                *index = end;
                break;
            }
            let child_name = nodes[*index].m_Name.clone();
            map.insert(child_name, self.read_node(nodes, index));
            *index += 1;
        }
        *index = end - 1;
        UnityValue::PPtr {
            file_id: map.get("m_FileID").and_then(|v| v.as_i32()).unwrap_or(0),
            path_id: map.get("m_PathID").and_then(|v| v.as_i64()).unwrap_or(0),
        }
    }

    fn read_class(&mut self, nodes: &[TypeTreeNode], index: &mut usize) -> UnityValue {
        let container_index = *index;
        let end = self.get_node_end(nodes, container_index);
        let mut map = BTreeMap::new();
        *index += 1;
        while *index < end {
            let child_node = &nodes[*index];
            if child_node.m_Name == "m_StreamData" && self.reader.pos + if streaming_offset_is_32bit(nodes, *index) { 12 } else { 16 } > self.obj_end {
                *index = self.get_node_end(nodes, *index) - 1;
                *index += 1;
                continue;
            }
            if self.reader.pos >= self.obj_end {
                *index = end;
                break;
            }
            let child_name = child_node.m_Name.clone();
            map.insert(child_name, self.read_node(nodes, index));
            *index += 1;
        }
        *index = end - 1;
        UnityValue::Map(map)
    }

    fn read_referenced_object(&mut self, nodes: &[TypeTreeNode], index: &mut usize) -> UnityValue {
        let container_index = *index;
        let end = self.get_node_end(nodes, container_index);
        let mut map = BTreeMap::new();
        *index += 1;
        while *index < end {
            let child_node = &nodes[*index];
            if child_node.m_Type == "ReferencedObjectData" {
                let mut found_nodes = None;
                if let Some(UnityValue::Map(type_map)) = map.get("type") {
                    let class_name = type_map.get("class").and_then(|v| v.as_str()).unwrap_or("");
                    let namespace = type_map.get("ns").and_then(|v| v.as_str()).unwrap_or("");
                    let assembly_name = type_map.get("asm").and_then(|v| v.as_str()).unwrap_or("");
                    if !class_name.is_empty() {
                        for ref_type in self.ref_types {
                            if ref_type.class_name == class_name && ref_type.namespace == namespace && ref_type.assembly_name == assembly_name {
                                found_nodes = Some(&ref_type.nodes);
                                break;
                            }
                        }
                        if found_nodes.is_none() {
                            println!("[WARNING] Referenced type not found in ref_types: class={}, ns={}, asm={}", class_name, namespace, assembly_name);
                        }
                    }
                }
                let val = if let Some(sub_nodes) = found_nodes {
                    let mut sub_reader = TypeTreeReader::new(self.reader, self.obj_end, self.ref_types, self.class_id);
                    sub_reader.read(sub_nodes)
                } else {
                    UnityValue::Null
                };
                map.insert(child_node.m_Name.clone(), val);
                *index = self.get_node_end(nodes, *index) - 1;
            } else {
                let child_name = child_node.m_Name.clone();
                map.insert(child_name, self.read_node(nodes, index));
            }
            *index += 1;
        }
        *index = end - 1;
        UnityValue::Map(map)
    }

    fn get_node_end(&self, nodes: &[TypeTreeNode], start_index: usize) -> usize {
        let level = nodes[start_index].m_Level;
        for i in (start_index + 1)..nodes.len() {
            if nodes[i].m_Level <= level {
                return i;
            }
        }
        nodes.len()
    }

    fn has_any_align_flag(&self, nodes: &[TypeTreeNode], start_index: usize) -> bool {
        let end = self.get_node_end(nodes, start_index);
        for i in start_index..end {
            if (nodes[i].m_MetaFlag & 0x4000) != 0 {
                return true;
            }
        }
        false
    }

    fn get_subtree_byte_size(&self, nodes: &[TypeTreeNode], start_index: usize) -> Option<usize> {
        if self.has_any_align_flag(nodes, start_index) {
            return None;
        }
        let root_node = &nodes[start_index];
        if root_node.m_ByteSize > 0 {
            return Some(root_node.m_ByteSize as usize);
        }
        let end = self.get_node_end(nodes, start_index);
        let mut total_size = 0;
        let mut i = start_index + 1;
        while i < end {
            let node = &nodes[i];
            if node.m_ByteSize > 0 {
                total_size += node.m_ByteSize as usize;
                i = self.get_node_end(nodes, i);
            } else {
                match node.m_Type.as_str() {
                    "string" | "TypelessData" | "StreamingInfo" => return None,
                    _ => {
                        if i + 1 < nodes.len() && nodes[i + 1].m_Type == "Array" {
                            return None;
                        } else {
                            i += 1;
                        }
                    }
                }
            }
        }
        Some(total_size)
    }

    pub fn seek_field(&mut self, nodes: &[TypeTreeNode], name: &str) -> bool {
        let mut index = 1;
        while index < nodes.len() {
            if nodes[index].m_Level == 1 && nodes[index].m_Name == name {
                return true;
            }
            self.skip_node(nodes, &mut index);
            index += 1;
        }
        false
    }

    fn skip_node(&mut self, nodes: &[TypeTreeNode], index: &mut usize) {
        let node = &nodes[*index];
        let align = (node.m_MetaFlag & 0x4000) != 0;
        match node.m_Type.as_str() {
            "bool" | "SInt8" | "UInt8" | "char" => {
                self.reader.pos += 1;
            }
            "SInt16" | "short" | "UInt16" | "unsigned short" => {
                self.reader.pos += 2;
            }
            "int" | "SInt32" | "unsigned int" | "UInt32" | "Type*" | "float" => {
                self.reader.pos += 4;
            }
            "long long" | "SInt64" | "unsigned long long" | "UInt64" | "FileSize" | "double" => {
                self.reader.pos += 8;
            }
            "string" => {
                self.skip_sized();
                self.reader.align(4);
                *index = self.get_node_end(nodes, *index) - 1;
            }
            "TypelessData" => {
                self.skip_sized();
                *index = self.get_node_end(nodes, *index) - 1;
            }
            "StreamingInfo" => {
                let end = self.get_node_end(nodes, *index);
                let obj_limit = self.obj_end.min(self.reader.data.len());
                let skip = if streaming_offset_is_32bit(nodes, *index) { 8 } else { 12 };
                self.reader.pos = self.reader.pos.saturating_add(skip).min(obj_limit);
                let len = self.reader.read_i32();
                if len > 0 && len < 10_000_000 {
                    self.reader.pos = self.reader.pos.saturating_add(len as usize).min(obj_limit);
                }
                self.reader.align(4);
                *index = end - 1;
            }
            _ => {
                if *index + 1 < nodes.len() && nodes[*index + 1].m_Type == "Array" {
                    self.skip_array(nodes, index);
                } else {
                    self.skip_class(nodes, index);
                }
            }
        }
        if align {
            self.reader.align(4);
        }
    }

    fn skip_array(&mut self, nodes: &[TypeTreeNode], index: &mut usize) {
        let container_index = *index;
        let array_node_index = container_index + 1;
        let end = self.get_node_end(nodes, container_index);
        let align_array = (nodes[array_node_index].m_MetaFlag & 0x4000) != 0;
        *index += 2;
        let size = self.reader.read_i32();
        let byte_element = nodes.get(array_node_index + 2).is_some_and(|e| matches!(e.m_Type.as_str(), "UInt8" | "SInt8" | "char")) && array_node_index + 3 == end;
        if byte_element {
            *index = end - 1;
            if size < 0 || size as usize > self.obj_end.saturating_sub(self.reader.pos) {
                self.reader.pos = self.obj_end.min(self.reader.data.len());
                return;
            }
            self.reader.pos += size as usize;
            if align_array {
                self.reader.align(4);
            }
            return;
        }
        if size < 0 || size as usize > self.obj_end.saturating_sub(self.reader.pos) {
            *index = end - 1;
            self.reader.pos = self.obj_end.min(self.reader.data.len());
            return;
        }
        *index += 1;
        let element_node_start = *index;
        if element_node_start >= end {
            *index = end - 1;
            self.reader.pos = self.obj_end.min(self.reader.data.len());
            return;
        }
        if nodes[element_node_start].m_Type == "string" && size > 0 {
            let peek_pos = self.reader.pos;
            if peek_pos + 4 <= self.reader.data.len() {
                let first_str_len = self.reader.read_i32();
                self.reader.pos = peek_pos;
                let remaining_obj_bytes = self.obj_end.saturating_sub(peek_pos);
                if first_str_len < 0 || (first_str_len as usize + 4) > remaining_obj_bytes {
                    self.reader.pos += size as usize;
                    if align_array {
                        self.reader.align(4);
                    }
                    *index = end - 1;
                    return;
                }
            }
        }
        if size > 0 {
            let obj_limit = self.obj_end.min(self.reader.data.len());
            if let Some(element_size) = self.get_subtree_byte_size(nodes, element_node_start) {
                self.reader.pos = element_size
                    .checked_mul(size as usize)
                    .and_then(|n| self.reader.pos.checked_add(n))
                    .map(|p| p.min(obj_limit))
                    .unwrap_or(obj_limit);
            } else {
                for _ in 0..size {
                    if self.reader.pos >= obj_limit {
                        break;
                    }
                    let mut element_index = element_node_start;
                    self.skip_node(nodes, &mut element_index);
                }
            }
        }
        *index = end - 1;
        if align_array {
            self.reader.align(4);
        }
    }

    fn skip_class(&mut self, nodes: &[TypeTreeNode], index: &mut usize) {
        let container_index = *index;
        let end = self.get_node_end(nodes, container_index);
        *index += 1;
        while *index < end {
            if self.reader.pos >= self.obj_end {
                *index = end;
                break;
            }
            self.skip_node(nodes, index);
            *index += 1;
        }
        *index = end - 1;
    }
}

fn streaming_offset_is_32bit(nodes: &[TypeTreeNode], index: usize) -> bool {
    nodes.get(index + 1).is_some_and(|node| node.m_Name == "offset" && matches!(node.m_Type.as_str(), "unsigned int" | "UInt32" | "int" | "SInt32"))
}
