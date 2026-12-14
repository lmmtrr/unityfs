use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use crate::serializedfile::TypeTreeNode;
use crate::unity_version::UnityVersion;

#[derive(Clone, Copy)]
enum Col {
    U16,
    U32,
    Str,
    Guid,
    Blob,
    Table(usize),
    Coded(usize),
}

const TYPE_REF: usize = 0x01;
const TYPE_DEF: usize = 0x02;
const FIELD: usize = 0x04;
const METHOD_DEF: usize = 0x06;
const MEMBER_REF: usize = 0x0A;
const CUSTOM_ATTRIBUTE: usize = 0x0C;
const TYPE_SPEC: usize = 0x1B;
const NESTED_CLASS: usize = 0x29;
const GENERIC_PARAM: usize = 0x2A;
const UNUSED: usize = 0xFF;

const CODED: [(u32, &[usize]); 13] = [
    (2, &[0x02, 0x01, 0x1B]),
    (2, &[0x04, 0x08, 0x17]),
    (5, &[0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x00, 0x0E, 0x17, 0x14, 0x11, 0x1A, 0x1B, 0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B]),
    (1, &[0x04, 0x08]),
    (2, &[0x02, 0x06, 0x20]),
    (3, &[0x02, 0x01, 0x1A, 0x06, 0x1B]),
    (1, &[0x14, 0x17]),
    (1, &[0x06, 0x0A]),
    (1, &[0x04, 0x06]),
    (2, &[0x26, 0x23, 0x27]),
    (3, &[UNUSED, UNUSED, 0x06, 0x0A, UNUSED]),
    (2, &[0x00, 0x1A, 0x23, 0x01]),
    (1, &[0x02, 0x06]),
];

const TYPE_DEF_OR_REF: usize = 0;
const HAS_CUSTOM_ATTRIBUTE: usize = 2;
const MEMBER_REF_PARENT: usize = 5;
const CUSTOM_ATTRIBUTE_TYPE: usize = 10;
const RESOLUTION_SCOPE: usize = 11;

fn schema(table: usize) -> &'static [Col] {
    use Col::*;
    match table {
        0x00 => &[U16, Str, Guid, Guid, Guid],
        0x01 => &[Coded(11), Str, Str],
        0x02 => &[U32, Str, Str, Coded(0), Table(0x04), Table(0x06)],
        0x03 => &[Table(0x04)],
        0x04 => &[U16, Str, Blob],
        0x05 => &[Table(0x06)],
        0x06 => &[U32, U16, U16, Str, Blob, Table(0x08)],
        0x07 => &[Table(0x08)],
        0x08 => &[U16, U16, Str],
        0x09 => &[Table(0x02), Coded(0)],
        0x0A => &[Coded(5), Str, Blob],
        0x0B => &[U16, Coded(1), Blob],
        0x0C => &[Coded(2), Coded(10), Blob],
        0x0D => &[Coded(3), Blob],
        0x0E => &[U16, Coded(4), Blob],
        0x0F => &[U16, U32, Table(0x02)],
        0x10 => &[U32, Table(0x04)],
        0x11 => &[Blob],
        0x12 => &[Table(0x02), Table(0x14)],
        0x13 => &[Table(0x14)],
        0x14 => &[U16, Str, Coded(0)],
        0x15 => &[Table(0x02), Table(0x17)],
        0x16 => &[Table(0x17)],
        0x17 => &[U16, Str, Blob],
        0x18 => &[U16, Table(0x06), Coded(6)],
        0x19 => &[Table(0x02), Coded(7), Coded(7)],
        0x1A => &[Str],
        0x1B => &[Blob],
        0x1C => &[U16, Coded(8), Str, Table(0x1A)],
        0x1D => &[U32, Table(0x04)],
        0x1E => &[U32, U32],
        0x1F => &[U32],
        0x20 => &[U32, U16, U16, U16, U16, U32, Blob, Str, Str],
        0x21 => &[U32],
        0x22 => &[U32, U32, U32],
        0x23 => &[U16, U16, U16, U16, U32, Blob, Str, Str, Blob],
        0x24 => &[U32, Table(0x23)],
        0x25 => &[U32, U32, U32, Table(0x23)],
        0x26 => &[U32, Str, Blob],
        0x27 => &[U32, U32, Str, Str, Coded(9)],
        0x28 => &[U32, U32, Str, Coded(9)],
        0x29 => &[Table(0x02), Table(0x02)],
        0x2A => &[U16, U16, Coded(12), Str],
        0x2B => &[Coded(7), Blob],
        0x2C => &[Table(0x2A), Coded(0)],
        _ => &[],
    }
}

#[derive(Default, Clone)]
struct Table {
    offset: usize,
    rows: u32,
    row_size: usize,
    cols: Vec<(usize, usize)>,
}

struct Metadata<'a> {
    data: &'a [u8],
    strings: (usize, usize),
    blobs: (usize, usize),
    tables: Vec<Table>,
}

fn u16_at(data: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(pos..pos + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(pos..pos + 4)?.try_into().ok()?))
}

impl<'a> Metadata<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let pe = u32_at(data, 0x3C)? as usize;
        if data.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let sections = u16_at(data, pe + 6)? as usize;
        let optional_size = u16_at(data, pe + 20)? as usize;
        let optional = pe + 24;
        let directories = optional + if u16_at(data, optional)? == 0x20B { 112 } else { 96 };
        let cli_rva = u32_at(data, directories + 14 * 8)?;
        let section_table = optional + optional_size;
        let to_offset = |rva: u32| -> Option<usize> {
            (0..sections).find_map(|i| {
                let s = section_table + i * 40;
                let (size, va, raw_size, raw) = (u32_at(data, s + 8)?, u32_at(data, s + 12)?, u32_at(data, s + 16)?, u32_at(data, s + 20)?);
                (rva >= va && rva < va + size.max(raw_size)).then(|| (rva - va + raw) as usize)
            })
        };
        let cli = to_offset(cli_rva)?;
        let root = to_offset(u32_at(data, cli + 8)?)?;
        if u32_at(data, root)? != 0x424A_5342 {
            return None;
        }
        let version_len = u32_at(data, root + 12)? as usize;
        let streams = u16_at(data, root + 18 + version_len)? as usize;
        let mut pos = root + 20 + version_len;
        let (mut tables_at, mut strings, mut blobs) = (None, (0, 0), (0, 0));
        for _ in 0..streams {
            let offset = root + u32_at(data, pos)? as usize;
            let size = u32_at(data, pos + 4)? as usize;
            let name_end = data.get(pos + 8..)?.iter().position(|&b| b == 0)?;
            let name = &data[pos + 8..pos + 8 + name_end];
            pos += 8 + (name_end + 4) / 4 * 4;
            match name {
                b"#~" | b"#-" => tables_at = Some(offset),
                b"#Strings" => strings = (offset, size),
                b"#Blob" => blobs = (offset, size),
                _ => {}
            }
        }
        let at = tables_at?;
        let heap = *data.get(at + 6)?;
        let valid = u64::from_le_bytes(data.get(at + 8..at + 16)?.try_into().ok()?);
        let mut rows = [0u32; 64];
        let mut pos = at + 24;
        for (i, row) in rows.iter_mut().enumerate() {
            if valid >> i & 1 == 1 {
                *row = u32_at(data, pos)?;
                pos += 4;
            }
        }
        if heap & 0x40 != 0 {
            pos += 4;
        }
        let index = |big: bool| if big { 4 } else { 2 };
        let size = |col: Col| -> usize {
            match col {
                Col::U16 => 2,
                Col::U32 => 4,
                Col::Str => index(heap & 1 != 0),
                Col::Guid => index(heap & 2 != 0),
                Col::Blob => index(heap & 4 != 0),
                Col::Table(t) => index(rows[t] > 0xFFFF),
                Col::Coded(c) => {
                    let (bits, targets) = CODED[c];
                    let max = targets.iter().filter(|&&t| t != UNUSED).map(|&t| rows[t]).max().unwrap_or(0);
                    index(max >= 1 << (16 - bits))
                }
            }
        };
        let mut tables = vec![Table::default(); 0x2D];
        for (t, table) in tables.iter_mut().enumerate() {
            let mut cols = Vec::new();
            let mut row_size = 0;
            for &col in schema(t) {
                cols.push((row_size, size(col)));
                row_size += size(col);
            }
            *table = Table { offset: pos, rows: rows[t], row_size, cols };
            pos += row_size * rows[t] as usize;
        }
        Some(Metadata { data, strings, blobs, tables })
    }

    fn rows(&self, table: usize) -> u32 {
        self.tables[table].rows
    }

    fn cell(&self, table: usize, row: u32, col: usize) -> u32 {
        let t = &self.tables[table];
        let (offset, size) = t.cols[col];
        let pos = t.offset + (row as usize - 1) * t.row_size + offset;
        if size == 2 { u16_at(self.data, pos).unwrap_or(0) as u32 } else { u32_at(self.data, pos).unwrap_or(0) }
    }

    fn string(&self, index: u32) -> String {
        let start = self.strings.0 + index as usize;
        let Some(rest) = self.data.get(start..self.strings.0 + self.strings.1) else { return String::new() };
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }

    fn blob(&self, index: u32) -> Vec<u8> {
        let start = self.blobs.0 + index as usize;
        let Some(rest) = self.data.get(start..self.blobs.0 + self.blobs.1) else { return Vec::new() };
        let mut pos = 0;
        let Some(len) = compressed(rest, &mut pos) else { return Vec::new() };
        rest.get(pos..pos + len as usize).map(<[u8]>::to_vec).unwrap_or_default()
    }
}

fn compressed(data: &[u8], pos: &mut usize) -> Option<u32> {
    let first = *data.get(*pos)?;
    let (value, len) = if first & 0x80 == 0 {
        (first as u32, 1)
    } else if first & 0xC0 == 0x80 {
        ((((first & 0x3F) as u32) << 8) | *data.get(*pos + 1)? as u32, 2)
    } else {
        ((((first & 0x1F) as u32) << 24) | (*data.get(*pos + 1)? as u32) << 16 | (*data.get(*pos + 2)? as u32) << 8 | *data.get(*pos + 3)? as u32, 4)
    };
    *pos += len;
    Some(value)
}

fn decode(coded: usize, value: u32) -> (usize, u32) {
    let (bits, targets) = CODED[coded];
    (targets.get((value & ((1 << bits) - 1)) as usize).copied().unwrap_or(UNUSED), value >> bits)
}

#[derive(Clone, Debug, PartialEq)]
enum Ty {
    Prim(u8),
    String,
    Object,
    Named { name: String, value_type: bool, args: Vec<Ty> },
    Var(u32),
    Array(Box<Ty>),
    Unsupported,
}

impl Ty {
    fn subst(&self, args: &[Ty]) -> Ty {
        match self {
            Ty::Var(n) => args.get(*n as usize).cloned().unwrap_or(Ty::Unsupported),
            Ty::Array(e) => Ty::Array(Box::new(e.subst(args))),
            Ty::Named { name, value_type, args: a } => Ty::Named { name: name.clone(), value_type: *value_type, args: a.iter().map(|t| t.subst(args)).collect() },
            other => other.clone(),
        }
    }

    fn name(&self) -> &str {
        match self {
            Ty::Named { name, .. } => name,
            Ty::String => "System.String",
            Ty::Object => "System.Object",
            _ => "",
        }
    }

    fn element(&self) -> Option<&Ty> {
        match self {
            Ty::Array(e) => Some(e),
            Ty::Named { name, args, .. } if name == "System.Collections.Generic.List`1" => args.first(),
            _ => None,
        }
    }
}

struct TypeDef {
    name: String,
    namespace: String,
    full_name: String,
    flags: u32,
    extends: Option<Ty>,
    fields: Vec<FieldDef>,
    attributes: Vec<String>,
}

struct FieldDef {
    name: String,
    flags: u16,
    ty: Ty,
    attributes: Vec<String>,
}

struct Module {
    file: String,
    types: Vec<TypeDef>,
}

fn read_module(file: String, data: &[u8]) -> Option<Module> {
    let md = Metadata::parse(data)?;
    let type_count = md.rows(TYPE_DEF);
    let mut enclosing = HashMap::new();
    for row in 1..=md.rows(NESTED_CLASS) {
        enclosing.insert(md.cell(NESTED_CLASS, row, 0), md.cell(NESTED_CLASS, row, 1));
    }
    let names: Vec<(String, String)> = (1..=type_count).map(|r| (md.string(md.cell(TYPE_DEF, r, 1)), md.string(md.cell(TYPE_DEF, r, 2)))).collect();
    let mut full_names = vec![String::new(); type_count as usize];
    for row in 1..=type_count {
        let mut chain = vec![row];
        let mut current = row;
        while let Some(&outer) = enclosing.get(&current) {
            if chain.contains(&outer) || chain.len() > 32 {
                break;
            }
            chain.push(outer);
            current = outer;
        }
        let outermost = &names[(*chain.last().unwrap() - 1) as usize];
        let mut full = if outermost.1.is_empty() { outermost.0.clone() } else { format!("{}.{}", outermost.1, outermost.0) };
        for &inner in chain.iter().rev().skip(1) {
            full = format!("{}/{}", full, names[(inner - 1) as usize].0);
        }
        full_names[(row - 1) as usize] = full;
    }
    let mut ref_names: Vec<String> = Vec::new();
    for row in 1..=md.rows(TYPE_REF) {
        let (table, index) = decode(RESOLUTION_SCOPE, md.cell(TYPE_REF, row, 0));
        let name = md.string(md.cell(TYPE_REF, row, 1));
        let namespace = md.string(md.cell(TYPE_REF, row, 2));
        let full = if table == TYPE_REF && index >= 1 && (index as usize) <= ref_names.len() {
            format!("{}/{}", ref_names[(index - 1) as usize], name)
        } else if namespace.is_empty() {
            name
        } else {
            format!("{}.{}", namespace, name)
        };
        ref_names.push(full);
    }
    let method_starts: Vec<u32> = (1..=type_count).map(|t| md.cell(TYPE_DEF, t, 5)).collect();
    let method_owner = |method: u32| -> Option<usize> { method_starts.partition_point(|&s| s <= method).checked_sub(1) };
    let ctx = SigContext { md: &md, full_names: &full_names, ref_names: &ref_names };
    let mut type_attrs: HashMap<u32, Vec<String>> = HashMap::new();
    let mut field_attrs: HashMap<u32, Vec<String>> = HashMap::new();
    for row in 1..=md.rows(CUSTOM_ATTRIBUTE) {
        let (parent_table, parent) = decode(HAS_CUSTOM_ATTRIBUTE, md.cell(CUSTOM_ATTRIBUTE, row, 0));
        if parent_table != TYPE_DEF && parent_table != FIELD {
            continue;
        }
        let (ctor_table, ctor) = decode(CUSTOM_ATTRIBUTE_TYPE, md.cell(CUSTOM_ATTRIBUTE, row, 1));
        let name = match ctor_table {
            METHOD_DEF => method_owner(ctor).map(|t| full_names[t].clone()),
            MEMBER_REF if ctor >= 1 && ctor <= md.rows(MEMBER_REF) => {
                let (class_table, class) = decode(MEMBER_REF_PARENT, md.cell(MEMBER_REF, ctor, 0));
                match class_table {
                    TYPE_DEF => full_names.get((class as usize).wrapping_sub(1)).cloned(),
                    TYPE_REF => ref_names.get((class as usize).wrapping_sub(1)).cloned(),
                    TYPE_SPEC => Some(ctx.type_spec(class).name().to_string()),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(name) = name {
            if parent_table == TYPE_DEF { type_attrs.entry(parent).or_default().push(name) } else { field_attrs.entry(parent).or_default().push(name) }
        }
    }
    let mut generic_owner = std::collections::HashSet::new();
    for row in 1..=md.rows(GENERIC_PARAM) {
        let (table, owner) = decode(12, md.cell(GENERIC_PARAM, row, 2));
        if table == TYPE_DEF {
            generic_owner.insert(owner);
        }
    }
    let field_count = md.rows(FIELD);
    let mut types = Vec::with_capacity(type_count as usize);
    for row in 1..=type_count {
        let start = md.cell(TYPE_DEF, row, 4).max(1);
        let end = if row < type_count { md.cell(TYPE_DEF, row + 1, 4) } else { field_count + 1 };
        let fields = (start..end.min(field_count + 1))
            .map(|f| {
                let sig = md.blob(md.cell(FIELD, f, 2));
                let mut pos = 1;
                FieldDef {
                    name: md.string(md.cell(FIELD, f, 1)),
                    flags: md.cell(FIELD, f, 0) as u16,
                    ty: if sig.first() == Some(&0x06) { ctx.parse(&sig, &mut pos) } else { Ty::Unsupported },
                    attributes: field_attrs.remove(&f).unwrap_or_default(),
                }
            })
            .collect();
        let extends = md.cell(TYPE_DEF, row, 3);
        let (name, namespace) = names[(row - 1) as usize].clone();
        let mut attributes = type_attrs.remove(&row).unwrap_or_default();
        if generic_owner.contains(&row) {
            attributes.push(GENERIC_MARK.to_string());
        }
        types.push(TypeDef {
            name,
            namespace,
            full_name: full_names[(row - 1) as usize].clone(),
            flags: md.cell(TYPE_DEF, row, 0),
            extends: (extends >> 2 != 0).then(|| ctx.coded_type(extends, false)),
            fields,
            attributes,
        });
    }
    Some(Module { file, types })
}

const GENERIC_MARK: &str = "<generic>";

struct SigContext<'a> {
    md: &'a Metadata<'a>,
    full_names: &'a [String],
    ref_names: &'a [String],
}

impl SigContext<'_> {
    fn coded_type(&self, value: u32, value_type: bool) -> Ty {
        let (table, index) = decode(TYPE_DEF_OR_REF, value);
        let name = match table {
            TYPE_DEF => self.full_names.get((index as usize).wrapping_sub(1)).cloned(),
            TYPE_REF => self.ref_names.get((index as usize).wrapping_sub(1)).cloned(),
            TYPE_SPEC => return self.type_spec(index),
            _ => None,
        };
        match name {
            Some(name) => Ty::Named { name, value_type, args: Vec::new() },
            None => Ty::Unsupported,
        }
    }

    fn type_spec(&self, index: u32) -> Ty {
        if index == 0 || index > self.md.rows(TYPE_SPEC) {
            return Ty::Unsupported;
        }
        let blob = self.md.blob(self.md.cell(TYPE_SPEC, index, 0));
        self.parse(&blob, &mut 0)
    }

    fn parse(&self, sig: &[u8], pos: &mut usize) -> Ty {
        let Some(&tag) = sig.get(*pos) else { return Ty::Unsupported };
        *pos += 1;
        match tag {
            0x1F | 0x20 => {
                let _ = compressed(sig, pos);
                self.parse(sig, pos)
            }
            0x02..=0x0D => Ty::Prim(tag),
            0x0E => Ty::String,
            0x1C => Ty::Object,
            0x18 | 0x19 => Ty::Prim(tag),
            0x11 | 0x12 => match compressed(sig, pos) {
                Some(v) => self.coded_type(v, tag == 0x11),
                None => Ty::Unsupported,
            },
            0x13 => compressed(sig, pos).map_or(Ty::Unsupported, Ty::Var),
            0x1D => Ty::Array(Box::new(self.parse(sig, pos))),
            0x15 => {
                let Some(&kind) = sig.get(*pos) else { return Ty::Unsupported };
                *pos += 1;
                let Some(v) = compressed(sig, pos) else { return Ty::Unsupported };
                let base = self.coded_type(v, kind == 0x11);
                let count = compressed(sig, pos).unwrap_or(0);
                let args = (0..count).map(|_| self.parse(sig, pos)).collect();
                match base {
                    Ty::Named { name, value_type, .. } => Ty::Named { name, value_type, args },
                    other => other,
                }
            }
            _ => Ty::Unsupported,
        }
    }
}

const UNITY_VALUE_TYPES: [&str; 14] = ["Vector3", "Vector2", "Vector4", "Rect", "RectInt", "Quaternion", "Matrix4x4", "Color", "Color32", "LayerMask", "Bounds", "BoundsInt", "Vector3Int", "Vector2Int"];
const SERIALIZABLE_UNITY_CLASSES: [&str; 4] = ["UnityEngine.AnimationCurve", "UnityEngine.Gradient", "UnityEngine.GUIStyle", "UnityEngine.RectOffset"];
const SERIALIZABLE_UNITY_STRUCTS: [&str; 4] = ["UnityEngine.Color32", "UnityEngine.Matrix4x4", "UnityEngine.Rendering.SphericalHarmonicsL2", "UnityEngine.PropertyName"];
const SERIALIZE_FIELD: &str = "UnityEngine.SerializeField";
const SERIALIZE_REFERENCE: &str = "UnityEngine.SerializeReference";
const COMPILER_GENERATED: &str = "System.Runtime.CompilerServices.CompilerGeneratedAttribute";
const MAX_DEPTH: usize = 10;

pub struct Assemblies {
    modules: Vec<Module>,
    types: HashMap<String, (usize, usize)>,
    cache: Mutex<BTreeMap<(String, String, String, UnityVersion), Option<Arc<[TypeTreeNode]>>>>,
}

static INSTALLED: RwLock<Option<Arc<Assemblies>>> = RwLock::new(None);

pub fn install(assemblies: Option<Arc<Assemblies>>) {
    *INSTALLED.write().unwrap() = assemblies;
}

pub fn installed() -> Option<Arc<Assemblies>> {
    INSTALLED.read().unwrap().clone()
}

type Gen = Result<(), ()>;

impl Assemblies {
    pub fn from_bytes(files: Vec<(String, Vec<u8>)>) -> Self {
        let modules: Vec<Module> = files.into_iter().filter_map(|(name, data)| read_module(name, &data)).collect();
        let mut types = HashMap::new();
        for (m, module) in modules.iter().enumerate() {
            for (t, def) in module.types.iter().enumerate() {
                types.entry(def.full_name.clone()).or_insert((m, t));
            }
        }
        Assemblies { modules, types, cache: Mutex::new(BTreeMap::new()) }
    }

    pub fn load_dir(dir: &Path) -> Result<Self, String> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {}", dir.display(), e))?.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
                if let Ok(data) = std::fs::read(&path) {
                    files.push((entry.file_name().to_string_lossy().into_owned(), data));
                }
            }
        }
        Ok(Self::from_bytes(files))
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn type_count(&self) -> usize {
        self.types.len()
    }

    fn def(&self, at: (usize, usize)) -> &TypeDef {
        &self.modules[at.0].types[at.1]
    }

    fn find(&self, ty: &Ty) -> Option<(usize, usize)> {
        self.types.get(ty.name()).copied()
    }

    fn find_class(&self, assembly: &str, namespace: &str, class: &str) -> Option<(usize, usize)> {
        let full = if namespace.is_empty() { class.to_string() } else { format!("{}.{}", namespace, class) };
        let stem = |s: &str| s.to_ascii_lowercase().trim_end_matches(".dll").to_string();
        let wanted = stem(assembly);
        self.modules
            .iter()
            .enumerate()
            .filter(|(_, m)| stem(&m.file) == wanted)
            .find_map(|(i, m)| m.types.iter().position(|t| t.full_name == full).map(|t| (i, t)))
            .or_else(|| self.types.get(&full).copied())
    }

    pub fn type_tree(&self, assembly: &str, namespace: &str, class: &str, version: &UnityVersion, base: &[TypeTreeNode]) -> Option<Arc<[TypeTreeNode]>> {
        let key = (assembly.to_string(), namespace.to_string(), class.to_string(), *version);
        if let Some(hit) = self.cache.lock().unwrap().get(&key) {
            return hit.clone();
        }
        let result = self.find_class(assembly, namespace, class).map(|at| {
            let mut generator = Generator { asm: self, version: *version, nodes: base.to_vec(), depth: 0 };
            generator.fields(at, &[], 1, true).ok();
            for (i, node) in generator.nodes.iter_mut().enumerate() {
                node.m_Index = i as i32;
            }
            Arc::from(generator.nodes)
        });
        self.cache.lock().unwrap().insert(key, result.clone());
        result
    }

    fn is_subclass(&self, ty: &Ty, names: &[&str]) -> bool {
        let mut current = ty.clone();
        for _ in 0..64 {
            if names.contains(&current.name()) {
                return true;
            }
            let Some(at) = self.find(&current) else { return false };
            let Some(next) = self.def(at).extends.clone() else { return false };
            current = next;
        }
        false
    }

    fn is_enum(&self, ty: &Ty) -> bool {
        self.find(ty).and_then(|at| self.def(at).extends.as_ref()).is_some_and(|e| e.name() == "System.Enum")
    }

    fn is_unity_object(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Named { name, value_type: false, .. } => {
                name == "UnityEngine.Object" || match self.find(ty) {
                    Some(_) => self.is_subclass(ty, &["UnityEngine.Object"]),
                    None => name.starts_with("UnityEngine.") && !SERIALIZABLE_UNITY_CLASSES.contains(&name.as_str()) && !name.contains('`'),
                }
            }
            _ => false,
        }
    }
}

fn unity_value_type(name: &str) -> bool {
    name.strip_prefix("UnityEngine.").is_some_and(|n| UNITY_VALUE_TYPES.contains(&n))
}

fn short_name(name: &str) -> &str {
    let short = name.rsplit(['.', '/']).next().unwrap_or(name);
    short.split('`').next().unwrap_or(short)
}

fn node(ty: &str, name: &str, level: usize, align: bool) -> TypeTreeNode {
    let size = match ty {
        "bool" | "SInt8" | "UInt8" => 1,
        "SInt16" | "UInt16" => 2,
        "SInt32" | "UInt32" | "int" | "unsigned int" | "float" => 4,
        "SInt64" | "UInt64" | "double" => 8,
        _ => -1,
    };
    TypeTreeNode {
        m_Version: 1,
        m_Level: level as i8,
        m_IsArray: ty == "Array",
        m_TypeStrOffset: 0,
        m_NameStrOffset: 0,
        m_ByteSize: size,
        m_Index: 0,
        m_MetaFlag: if align { 0x4000 } else { 0 },
        m_RefTypeHash: 0,
        m_Type: ty.to_string(),
        m_Name: name.to_string(),
    }
}

struct Generator<'a> {
    asm: &'a Assemblies,
    version: UnityVersion,
    nodes: Vec<TypeTreeNode>,
    depth: usize,
}

impl<'a> Generator<'a> {
    fn modern(&self, at_least: (u16, u16)) -> bool {
        self.version.is_empty() || self.version >= at_least
    }

    fn non_serialized(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Named { name, .. } => {
                name.starts_with("System.")
                    || name == "UnityEngine.MonoBehaviour"
                    || name == "UnityEngine.ScriptableObject"
                    || self.asm.is_enum(ty)
                    || self.asm.find(ty).is_some_and(|at| self.asm.def(at).attributes.iter().any(|a| a == GENERIC_MARK) && matches!(ty, Ty::Named { args, .. } if args.is_empty()))
            }
            _ => true,
        }
    }

    fn fields(&mut self, at: (usize, usize), args: &[Ty], level: usize, top: bool) -> Gen {
        let asm: &'a Assemblies = self.asm;
        let def = asm.def(at);
        let mut chain: Vec<((usize, usize), Vec<Ty>)> = Vec::new();
        let mut base = def.extends.as_ref().map(|e| e.subst(args));
        while let Some(ty) = base.filter(|b| !self.non_serialized(b)) {
            let Some(found) = self.asm.find(&ty) else { return Err(()) };
            if chain.len() > 32 {
                return Err(());
            }
            let base_args = match &ty {
                Ty::Named { args, .. } => args.clone(),
                _ => Vec::new(),
            };
            base = self.asm.def(found).extends.as_ref().map(|e| e.subst(&base_args));
            chain.push((found, base_args));
        }
        let mut list: Vec<(&'a FieldDef, &'a TypeDef, Vec<Ty>)> = Vec::new();
        for i in (0..chain.len()).rev() {
            let (found, base_args) = &chain[i];
            let base_def = asm.def(*found);
            for field in &base_def.fields {
                let hidden = def.fields.iter().any(|f| f.name == field.name) || chain[..i].iter().any(|(c, _)| asm.def(*c).fields.iter().any(|f| f.name == field.name));
                if !hidden {
                    list.push((field, base_def, base_args.clone()));
                }
            }
        }
        for field in &def.fields {
            list.push((field, def, args.to_vec()));
        }
        for (field, declaring, field_args) in list {
            let mark = self.nodes.len();
            let result = self.will_serialize(field, declaring, &field_args).and_then(|will| {
                if will {
                    let unity_value = declaring.namespace == "UnityEngine" && UNITY_VALUE_TYPES.contains(&declaring.name.as_str());
                    self.emit(&field.ty.subst(&field_args), &field.name, level, false, unity_value)
                } else {
                    Ok(())
                }
            });
            if result.is_err() {
                self.nodes.truncate(mark);
                return if top { Ok(()) } else { Err(()) };
            }
        }
        Ok(())
    }

    fn will_serialize(&self, field: &FieldDef, declaring: &TypeDef, args: &[Ty]) -> Result<bool, ()> {
        let flags = field.flags;
        if flags & 0x10 != 0 || flags & 0x20 != 0 || flags & 0x40 != 0 || flags & 0x80 != 0 {
            return Ok(false);
        }
        let has = |name: &str| field.attributes.iter().any(|a| a == name);
        let unity_value = declaring.namespace == "UnityEngine" && UNITY_VALUE_TYPES.contains(&declaring.name.as_str());
        if flags & 7 != 6 && !unity_value && !has(SERIALIZE_FIELD) && !has(SERIALIZE_REFERENCE) {
            return Ok(false);
        }
        if field.attributes.iter().any(|a| a == "System.Runtime.CompilerServices.FixedBufferAttribute") {
            return Err(());
        }
        let ty = field.ty.subst(args);
        if has(SERIALIZE_REFERENCE) {
            return Err(());
        }
        if !self.asm.is_unity_object(&ty) && ty.name() == declaring.full_name && !ty.name().is_empty() {
            return Ok(false);
        }
        if let Some(element) = ty.element() {
            return Ok(element.element().is_none() && self.serializable(element)?);
        }
        self.serializable(&ty)
    }

    fn serializable(&self, ty: &Ty) -> Result<bool, ()> {
        Ok(match ty {
            Ty::String => true,
            Ty::Prim(p) => (0x02..=0x0D).contains(p),
            Ty::Object | Ty::Var(_) | Ty::Array(_) | Ty::Unsupported => false,
            Ty::Named { name, value_type, args } => {
                if name == "System.Collections.Generic.List`1" || name == "System.Collections.Generic.Dictionary`2" {
                    return Ok(false);
                }
                if name == "UnityEngine.ExposedReference`1" {
                    return Ok(true);
                }
                if !args.is_empty() && !self.modern((2020, 1)) {
                    return Ok(false);
                }
                if *value_type {
                    if SERIALIZABLE_UNITY_STRUCTS.contains(&name.as_str()) || unity_value_type(name) || name.starts_with("UnityEngine.LazyLoadReference`1") {
                        return Ok(true);
                    }
                    if self.asm.is_enum(ty) {
                        return Ok(true);
                    }
                    let Some(at) = self.asm.find(ty) else { return if name.starts_with("System.") { Ok(false) } else { Err(()) } };
                    let def = self.asm.def(at);
                    return Ok(!self.non_serialized(ty) && def.flags & 0x2000 != 0 && !def.attributes.iter().any(|a| a == COMPILER_GENERATED));
                }
                if self.asm.is_unity_object(ty) || SERIALIZABLE_UNITY_CLASSES.contains(&name.as_str()) {
                    return Ok(true);
                }
                if self.non_serialized(ty) {
                    return Ok(false);
                }
                let Some(at) = self.asm.find(ty) else { return Err(()) };
                if self.asm.is_subclass(ty, &["System.Delegate", "System.MulticastDelegate"]) {
                    return Ok(false);
                }
                let def = self.asm.def(at);
                def.flags & 0x2000 != 0 && !def.attributes.iter().any(|a| a == COMPILER_GENERATED)
            }
        })
    }

    fn is_struct(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Named { value_type: true, .. }) && !self.asm.is_enum(ty)
    }

    fn requires_alignment(ty: &Ty) -> bool {
        match ty {
            Ty::Prim(p) => matches!(p, 0x02..=0x07),
            _ => ty.element().is_some_and(Self::requires_alignment),
        }
    }

    fn push(&mut self, ty: &str, name: &str, level: usize, align: bool) {
        self.nodes.push(node(ty, name, level, align));
    }

    fn pptr(&mut self, class: &str, name: &str, level: usize) {
        self.push(&format!("PPtr<{}>", class), name, level, false);
        self.push("int", "m_FileID", level + 1, false);
        self.push(if self.modern((5, 0)) { "SInt64" } else { "int" }, "m_PathID", level + 1, false);
    }

    fn string(&mut self, name: &str, level: usize) {
        self.push("string", name, level, false);
        self.push("Array", "Array", level + 1, true);
        self.push("int", "size", level + 2, false);
        self.push("char", "data", level + 2, false);
    }

    fn floats(&mut self, ty: &str, name: &str, level: usize, fields: &[&str], align: bool) {
        self.push(ty, name, level, align);
        for f in fields {
            self.push("float", f, level + 1, false);
        }
    }

    fn ints(&mut self, ty: &str, name: &str, level: usize, fields: &[&str], align: bool) {
        self.push(ty, name, level, align);
        for f in fields {
            self.push("int", f, level + 1, false);
        }
    }

    fn color32(&mut self, name: &str, level: usize, align: bool) {
        self.push("ColorRGBA", name, level, align);
        self.push("unsigned int", "rgba", level + 1, false);
    }

    fn builtin(&mut self, full: &str, name: &str, level: usize, align: bool) -> bool {
        match full {
            "UnityEngine.Vector2" => self.floats("Vector2f", name, level, &["x", "y"], align),
            "UnityEngine.Vector3" => self.floats("Vector3f", name, level, &["x", "y", "z"], align),
            "UnityEngine.Vector4" => self.floats("Vector4f", name, level, &["x", "y", "z", "w"], align),
            "UnityEngine.Quaternion" => self.floats("Quaternionf", name, level, &["x", "y", "z", "w"], align),
            "UnityEngine.Color" => self.floats("ColorRGBA", name, level, &["r", "g", "b", "a"], align),
            "UnityEngine.Rect" => self.floats("Rectf", name, level, &["x", "y", "width", "height"], align),
            "UnityEngine.Vector2Int" => self.ints("int2_storage", name, level, &["x", "y"], align),
            "UnityEngine.Vector3Int" => self.ints("int3_storage", name, level, &["x", "y", "z"], align),
            "UnityEngine.RectInt" => self.ints("RectInt", name, level, &["x", "y", "width", "height"], align),
            "UnityEngine.Color32" => self.color32(name, level, align),
            "UnityEngine.LayerMask" => {
                self.push("BitField", name, level, align);
                self.push("UInt32", "m_Bits", level + 1, false);
            }
            "UnityEngine.Bounds" => {
                self.push("AABB", name, level, align);
                self.floats("Vector3f", "m_Center", level + 1, &["x", "y", "z"], false);
                self.floats("Vector3f", "m_Extent", level + 1, &["x", "y", "z"], false);
            }
            "UnityEngine.BoundsInt" => {
                self.push("BoundsInt", name, level, align);
                self.ints("int3_storage", "m_Position", level + 1, &["x", "y", "z"], false);
                self.ints("int3_storage", "m_Size", level + 1, &["x", "y", "z"], false);
            }
            "UnityEngine.Matrix4x4" => {
                let cells: Vec<String> = (0..16).map(|i| format!("e{}{}", i % 4, i / 4)).collect();
                let names: Vec<&str> = cells.iter().map(String::as_str).collect();
                self.floats("Matrix4x4f", name, level, &names, align);
            }
            "UnityEngine.Rendering.SphericalHarmonicsL2" => {
                let cells: Vec<String> = (0..27).map(|i| format!("sh[{:2}]", i)).collect();
                let names: Vec<&str> = cells.iter().map(String::as_str).collect();
                self.floats("SphericalHarmonicsL2", name, level, &names, align);
            }
            "UnityEngine.PropertyName" => {
                self.push("PropertyName", name, level, align);
                self.string("id", level + 1);
            }
            "UnityEngine.ExposedReference`1" => {
                self.push("ExposedReference", name, level, align);
                self.push("PropertyName", "exposedName", level + 1, false);
                self.string("id", level + 2);
                self.pptr("Object", "defaultValue", level + 1);
            }
            "UnityEngine.RectOffset" => self.ints("RectOffset", name, level, &["m_Left", "m_Right", "m_Top", "m_Bottom"], align),
            "UnityEngine.AnimationCurve" => {
                self.push("AnimationCurve", name, level, align);
                self.push("vector", "m_Curve", level + 1, false);
                self.push("Array", "Array", level + 2, false);
                self.push("int", "size", level + 3, false);
                self.push("Keyframe", "data", level + 3, false);
                for f in ["time", "value", "inSlope", "outSlope"] {
                    self.push("float", f, level + 4, false);
                }
                if self.modern((2018, 1)) {
                    self.push("int", "weightedMode", level + 4, false);
                    self.push("float", "inWeight", level + 4, false);
                    self.push("float", "outWeight", level + 4, false);
                }
                self.push("int", "m_PreInfinity", level + 1, false);
                self.push("int", "m_PostInfinity", level + 1, false);
                if self.modern((5, 3)) {
                    self.push("int", "m_RotationOrder", level + 1, false);
                }
            }
            "UnityEngine.Gradient" => {
                self.push("Gradient", name, level, align);
                for i in 0..8 {
                    if self.modern((5, 6)) {
                        self.floats("ColorRGBA", &format!("key{}", i), level + 1, &["r", "g", "b", "a"], false);
                    } else {
                        self.color32(&format!("key{}", i), level + 1, false);
                    }
                }
                for prefix in ["ctime", "atime"] {
                    for i in 0..8 {
                        self.push("UInt16", &format!("{}{}", prefix, i), level + 1, false);
                    }
                }
                if self.modern((5, 5)) {
                    self.push("int", "m_Mode", level + 1, false);
                }
                if self.modern((2022, 2)) {
                    self.push("SInt8", "m_ColorSpace", level + 1, false);
                }
                self.push("UInt8", "m_NumColorKeys", level + 1, false);
                self.push("UInt8", "m_NumAlphaKeys", level + 1, true);
            }
            "UnityEngine.GUIStyle" => {
                self.push("GUIStyle", name, level, align);
                self.string("m_Name", level + 1);
                for state in ["m_Normal", "m_Hover", "m_Active", "m_Focused", "m_OnNormal", "m_OnHover", "m_OnActive", "m_OnFocused"] {
                    self.push("GUIStyleState", state, level + 1, false);
                    self.pptr("Texture2D", "m_Background", level + 2);
                    self.floats("ColorRGBA", "m_TextColor", level + 2, &["r", "g", "b", "a"], false);
                }
                for offset in ["m_Border", "m_Margin", "m_Padding", "m_Overflow"] {
                    self.ints("RectOffset", offset, level + 1, &["m_Left", "m_Right", "m_Top", "m_Bottom"], false);
                }
                self.pptr("Font", "m_Font", level + 1);
                self.push("int", "m_FontSize", level + 1, false);
                self.push("int", "m_FontStyle", level + 1, false);
                self.push("int", "m_Alignment", level + 1, false);
                self.push("bool", "m_WordWrap", level + 1, false);
                self.push("bool", "m_RichText", level + 1, true);
                self.push("int", "m_TextClipping", level + 1, false);
                self.push("int", "m_ImagePosition", level + 1, false);
                self.floats("Vector2f", "m_ContentOffset", level + 1, &["x", "y"], false);
                self.push("float", "m_FixedWidth", level + 1, false);
                self.push("float", "m_FixedHeight", level + 1, false);
                self.push("bool", "m_StretchWidth", level + 1, false);
                self.push("bool", "m_StretchHeight", level + 1, true);
            }
            _ => return false,
        }
        true
    }

    fn emit(&mut self, ty: &Ty, name: &str, level: usize, element: bool, unity_value: bool) -> Gen {
        let mut align = !unity_value && (self.is_struct(ty) || Self::requires_alignment(ty));
        match ty {
            Ty::Prim(p) => {
                let prim = match p {
                    0x02 => "bool",
                    0x04 => "SInt8",
                    0x05 => "UInt8",
                    0x06 => "SInt16",
                    0x03 | 0x07 => "UInt16",
                    0x08 => "SInt32",
                    0x09 => "UInt32",
                    0x0A => "SInt64",
                    0x0B => "UInt64",
                    0x0C => "float",
                    0x0D => "double",
                    _ => return Err(()),
                };
                if element {
                    align = false;
                }
                self.push(prim, name, level, align);
                Ok(())
            }
            Ty::String => {
                self.string(name, level);
                Ok(())
            }
            _ if self.asm.is_enum(ty) => {
                self.push("SInt32", name, level, align);
                Ok(())
            }
            _ if ty.element().is_some() => {
                let element_ty = ty.element().unwrap().clone();
                let type_name = match ty {
                    Ty::Array(_) => "vector".to_string(),
                    other => short_name(other.name()).to_string(),
                };
                self.push(&type_name, name, level, align);
                self.push("Array", "Array", level + 1, false);
                self.push("int", "size", level + 2, false);
                self.emit(&element_ty, "data", level + 2, true, unity_value)
            }
            Ty::Named { name: full, .. } => {
                if self.asm.is_unity_object(ty) {
                    self.pptr(short_name(full), name, level);
                    return Ok(());
                }
                if self.builtin(full, name, level, align) {
                    return Ok(());
                }
                let Some(at) = self.asm.find(ty) else { return Err(()) };
                if self.depth >= MAX_DEPTH {
                    return Err(());
                }
                let args = match ty {
                    Ty::Named { args, .. } => args.clone(),
                    _ => Vec::new(),
                };
                self.push(short_name(full), name, level, align);
                self.depth += 1;
                let result = self.fields(at, &args, level + 1, false);
                self.depth -= 1;
                result
            }
            _ => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, value_type: bool) -> Ty {
        Ty::Named { name: name.to_string(), value_type, args: Vec::new() }
    }

    fn field(name: &str, flags: u16, ty: Ty, attributes: &[&str]) -> FieldDef {
        FieldDef { name: name.to_string(), flags, ty, attributes: attributes.iter().map(|s| s.to_string()).collect() }
    }

    fn class(namespace: &str, name: &str, flags: u32, extends: Option<Ty>, fields: Vec<FieldDef>) -> TypeDef {
        let full_name = if namespace.is_empty() { name.to_string() } else { format!("{}.{}", namespace, name) };
        TypeDef { name: name.to_string(), namespace: namespace.to_string(), full_name, flags, extends, fields, attributes: Vec::new() }
    }

    fn assemblies(types: Vec<TypeDef>) -> Assemblies {
        let mut map = HashMap::new();
        for (i, t) in types.iter().enumerate() {
            map.insert(t.full_name.clone(), (0, i));
        }
        Assemblies { modules: vec![Module { file: "Assembly-CSharp.dll".to_string(), types }], types: map, cache: Mutex::new(BTreeMap::new()) }
    }

    fn summary(nodes: &[TypeTreeNode]) -> Vec<String> {
        nodes.iter().map(|n| format!("{}{} {}{}", " ".repeat(n.m_Level as usize), n.m_Type, n.m_Name, if n.m_MetaFlag & 0x4000 != 0 { " align" } else { "" })).collect()
    }

    #[test]
    fn generates_unity_serialization_layout() {
        const PUBLIC: u16 = 6;
        const PRIVATE: u16 = 1;
        let mono = named("UnityEngine.MonoBehaviour", false);
        let types = vec![
            class("UnityEngine", "Object", 0, None, Vec::new()),
            class("UnityEngine", "Component", 0, Some(named("UnityEngine.Object", false)), Vec::new()),
            class("UnityEngine", "MonoBehaviour", 0, Some(named("UnityEngine.Component", false)), Vec::new()),
            class("Game", "Mode", 0x100, Some(named("System.Enum", true)), vec![field("value__", PUBLIC, Ty::Prim(0x05), &[])]),
            class("Game", "Entry", 0x2000, Some(named("System.Object", false)), vec![field("id", PUBLIC, Ty::Prim(0x08), &[]), field("flag", PUBLIC, Ty::Prim(0x02), &[])]),
            class("Game", "Pair", 0x2000 | 0x100, Some(named("System.ValueType", true)), vec![field("a", PUBLIC, Ty::Prim(0x0C), &[]), field("b", PUBLIC, Ty::Prim(0x05), &[])]),
            class("Game", "Base", 0, Some(mono.clone()), vec![field("baseValue", PUBLIC, Ty::Prim(0x08), &[]), field("hidden", PRIVATE, Ty::Prim(0x08), &[])]),
            class("Game", "Sample", 0, Some(named("Game.Base", false)), vec![
                field("count", PUBLIC, Ty::Prim(0x08), &[]),
                field("secret", PRIVATE, Ty::Prim(0x08), &[SERIALIZE_FIELD]),
                field("skipped", PRIVATE, Ty::Prim(0x08), &[]),
                field("constant", PUBLIC | 0x10 | 0x40, Ty::Prim(0x08), &[]),
                field("label", PUBLIC, Ty::String, &[]),
                field("mode", PUBLIC, named("Game.Mode", true), &[]),
                field("bytes", PUBLIC, Ty::Array(Box::new(Ty::Prim(0x05))), &[]),
                field("entries", PUBLIC, Ty::Named { name: "System.Collections.Generic.List`1".to_string(), value_type: false, args: vec![named("Game.Entry", false)] }, &[]),
                field("pair", PUBLIC, named("Game.Pair", true), &[]),
                field("position", PUBLIC, named("UnityEngine.Vector3", true), &[]),
                field("target", PUBLIC, named("UnityEngine.Transform", false), &[]),
                field("lookup", PUBLIC, Ty::Named { name: "System.Collections.Generic.Dictionary`2".to_string(), value_type: false, args: vec![Ty::String, Ty::Prim(0x08)] }, &[]),
                field("enabled", PUBLIC, Ty::Prim(0x02), &[]),
            ]),
        ];
        let asm = assemblies(types);
        let base = vec![node("MonoBehaviour", "Base", 0, false)];
        let nodes = asm.type_tree("Assembly-CSharp", "Game", "Sample", &UnityVersion::empty(), &base).unwrap();
        assert_eq!(summary(&nodes), vec![
            "MonoBehaviour Base",
            " SInt32 baseValue",
            " SInt32 count",
            " SInt32 secret",
            " string label",
            "  Array Array align",
            "   int size",
            "   char data",
            " SInt32 mode",
            " vector bytes align",
            "  Array Array",
            "   int size",
            "   UInt8 data",
            " List entries",
            "  Array Array",
            "   int size",
            "   Entry data",
            "    SInt32 id",
            "    bool flag align",
            " Pair pair align",
            "  float a",
            "  UInt8 b align",
            " Vector3f position align",
            "  float x",
            "  float y",
            "  float z",
            " PPtr<Transform> target",
            "  int m_FileID",
            "  SInt64 m_PathID",
            " bool enabled align",
        ]);
        assert_eq!(nodes.iter().map(|n| n.m_Index).collect::<Vec<_>>(), (0..nodes.len() as i32).collect::<Vec<_>>());
        assert_eq!(nodes[1].m_ByteSize, 4);
    }

    #[test]
    fn stops_before_unresolvable_fields() {
        let types = vec![
            class("UnityEngine", "MonoBehaviour", 0, None, Vec::new()),
            class("", "Partial", 0, Some(named("UnityEngine.MonoBehaviour", false)), vec![
                field("first", 6, Ty::Prim(0x0C), &[]),
                field("unknown", 6, named("Other.Missing", true), &[]),
                field("after", 6, Ty::Prim(0x0C), &[]),
            ]),
        ];
        let asm = assemblies(types);
        let nodes = asm.type_tree("Assembly-CSharp.dll", "", "Partial", &UnityVersion::empty(), &[node("MonoBehaviour", "Base", 0, false)]).unwrap();
        assert_eq!(summary(&nodes), vec!["MonoBehaviour Base", " float first"]);
        assert!(asm.type_tree("Assembly-CSharp.dll", "", "Nope", &UnityVersion::empty(), &[]).is_none());
    }

    #[test]
    fn rejects_non_pe_data() {
        assert!(Metadata::parse(b"not a pe file at all, just bytes........................................").is_none());
        assert_eq!(Assemblies::from_bytes(vec![("x.dll".to_string(), vec![0; 128])]).module_count(), 0);
    }
}
