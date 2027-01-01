use crate::bundle::BundleFile;
use crate::reader::{Endian, Reader};
use crate::serializedfile::SerializedFile;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const ANIMATION_CLIP: i32 = 74;
const ASSET_BUNDLE: i32 = 142;
const OLDEST_FORMAT: u32 = 17;
const LARGE_FILE_FORMAT: u32 = 22;
const DATA_ALIGN: usize = 16;
const BLOCK_SIZE: usize = 128 * 1024;
const LZ4: u16 = 2;
const DIRECTORY_COMBINED: u32 = 0x40;
const SERIALIZED_NODE: u32 = 4;

pub fn clip_bundle(path: &Path, wanted: impl Fn(&str) -> bool) -> Result<Option<Vec<u8>>, String> {
    let bundle = BundleFile::open_path(path)?;
    let mut nodes = Vec::new();
    for (i, node) in bundle.nodes.iter().enumerate().filter(|(_, n)| !n.is_raw_stream() && n.size >= 20) {
        if let Some(data) = clip_file(bundle.read_node(i)?, &bundle, &wanted)? {
            nodes.push((renamed(&node.name), data));
        }
    }
    if nodes.is_empty() {
        return Ok(None);
    }
    write_bundle(&bundle, &nodes).map(Some)
}

fn renamed(name: &str) -> String {
    let hash: String = (0..4).map(|part| format!("{:08x}", crc32fast::hash(format!("clips{part}:{name}").as_bytes()))).collect();
    format!("CAB-{hash}")
}

struct KeptObject {
    path_id: i64,
    type_index: i32,
    data: Vec<u8>,
}

fn clip_file(data: Vec<u8>, bundle: &BundleFile, wanted: &impl Fn(&str) -> bool) -> Result<Option<Vec<u8>>, String> {
    let mut reader = Reader::new(data, bundle.engine_version.clone());
    let file = SerializedFile::read(&mut reader);
    let bytes: &[u8] = &file.data;
    if !file.objects.iter().any(|o| o.class_id == ANIMATION_CLIP) {
        return Ok(None);
    }
    if file.version < OLDEST_FORMAT || file.endian != Endian::Little {
        return Err(format!("serialized file format {} cannot be rewritten", file.version));
    }
    let table = ObjectTable::locate(&file, bundle)?;
    let object = |i: usize| -> Result<&[u8], String> {
        let o = &file.objects[i];
        o.byte_start.checked_add(o.byte_size).and_then(|end| bytes.get(o.byte_start..end)).ok_or_else(|| "object out of file".to_string())
    };
    let mut clips = Vec::new();
    let mut kept = Vec::new();
    for (i, o) in file.objects.iter().enumerate().filter(|(_, o)| o.class_id == ANIMATION_CLIP) {
        let data = object(i)?;
        let name = Cursor { data, pos: 0 }.string()?;
        if wanted(&name) {
            clips.push((o.path_id, name));
            kept.push(KeptObject { path_id: o.path_id, type_index: table.type_indices[i], data: data.to_vec() });
        }
    }
    if clips.is_empty() {
        return Ok(None);
    }
    for (i, o) in file.objects.iter().enumerate().filter(|(_, o)| o.class_id == ASSET_BUNDLE) {
        let fields: Vec<&str> = o.serialized_type.iter().flat_map(|t| t.nodes.iter()).filter(|n| n.m_Level == 1).map(|n| n.m_Name.as_str()).collect();
        if fields.starts_with(&["m_Name", "m_PreloadTable", "m_Container", "m_MainAsset"]) {
            kept.push(KeptObject { path_id: o.path_id, type_index: table.type_indices[i], data: clip_asset_bundle(object(i)?, &clips)? });
        }
    }
    kept.sort_by_key(|o| o.path_id);
    Ok(Some(write_file(bytes, file.version, &table, &kept)))
}

struct ObjectTable {
    start: usize,
    end: usize,
    metadata_end: usize,
    type_indices: Vec<i32>,
}

impl ObjectTable {
    fn locate(file: &SerializedFile, bundle: &BundleFile) -> Result<Self, String> {
        let bytes: &[u8] = &file.data;
        let large = file.version >= LARGE_FILE_FORMAT;
        let metadata_end = SerializedFile::metadata_extent(bytes).map(|end| end as usize).filter(|&end| end <= bytes.len()).ok_or("metadata out of file")?;
        let mut reader = Reader { data: file.data.clone(), pos: if large { 48 } else { 20 }, endian: file.endian, unity_version: bundle.engine_version.clone() };
        reader.read_string_null();
        reader.read_i32();
        let has_type_tree = reader.read_u8() != 0;
        let type_count = reader.read_i32();
        if type_count < 0 {
            return Err("invalid type count".to_string());
        }
        for _ in 0..type_count {
            if reader.pos >= metadata_end {
                break;
            }
            SerializedFile::read_type(&mut reader, file.version, has_type_tree, false);
        }
        let start = reader.pos;
        if reader.read_i32() as usize != file.objects.len() {
            return Err("object table not found".to_string());
        }
        let mut type_indices = Vec::with_capacity(file.objects.len());
        for object in &file.objects {
            reader.align(4);
            if reader.read_i64() != object.path_id {
                return Err("object table does not match".to_string());
            }
            reader.read_bytes(if large { 12 } else { 8 });
            type_indices.push(reader.read_i32());
        }
        if reader.pos > metadata_end {
            return Err("object table out of metadata".to_string());
        }
        Ok(Self { start, end: reader.pos, metadata_end, type_indices })
    }
}

fn write_file(source: &[u8], version: u32, table: &ObjectTable, objects: &[KeptObject]) -> Vec<u8> {
    let large = version >= LARGE_FILE_FORMAT;
    let mut out = source[..table.start].to_vec();
    out.extend((objects.len() as i32).to_le_bytes());
    let mut offset = 0;
    for object in objects {
        pad(&mut out, 4);
        out.extend(object.path_id.to_le_bytes());
        if large {
            out.extend((offset as i64).to_le_bytes());
        } else {
            out.extend((offset as u32).to_le_bytes());
        }
        out.extend((object.data.len() as u32).to_le_bytes());
        out.extend(object.type_index.to_le_bytes());
        offset = (offset + object.data.len()).next_multiple_of(DATA_ALIGN);
    }
    out.extend(&source[table.end..table.metadata_end]);
    let header_size = if large { 48 } else { 20 };
    let metadata_size = (out.len() - header_size) as u32;
    pad(&mut out, DATA_ALIGN);
    let data_offset = out.len();
    for object in objects {
        pad(&mut out, DATA_ALIGN);
        out.extend(&object.data);
    }
    let file_size = out.len();
    if large {
        out[20..24].copy_from_slice(&metadata_size.to_be_bytes());
        out[24..32].copy_from_slice(&(file_size as i64).to_be_bytes());
        out[32..40].copy_from_slice(&(data_offset as i64).to_be_bytes());
    } else {
        out[0..4].copy_from_slice(&metadata_size.to_be_bytes());
        out[4..8].copy_from_slice(&(file_size as u32).to_be_bytes());
        out[12..16].copy_from_slice(&(data_offset as u32).to_be_bytes());
    }
    out
}

fn pad(out: &mut Vec<u8>, align: usize) {
    out.resize(out.len().next_multiple_of(align), 0);
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(len).filter(|&end| end <= self.data.len()).ok_or("object data ends early")?;
        let bytes = &self.data[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn int(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    fn count(&mut self) -> Result<usize, String> {
        usize::try_from(self.int()?).map_err(|_| "negative count".to_string())
    }

    fn string(&mut self) -> Result<String, String> {
        let len = self.count()?;
        let text = String::from_utf8_lossy(self.bytes(len)?).into_owned();
        self.pos = self.pos.next_multiple_of(4).min(self.data.len());
        Ok(text)
    }

    fn pointer(&mut self) -> Result<(i32, i64), String> {
        Ok((self.int()?, i64::from_le_bytes(self.bytes(8)?.try_into().unwrap())))
    }
}

fn put_string(out: &mut Vec<u8>, text: &str) {
    out.extend((text.len() as i32).to_le_bytes());
    out.extend(text.as_bytes());
    pad(out, 4);
}

fn put_pointer(out: &mut Vec<u8>, (file_id, path_id): (i32, i64)) {
    out.extend(file_id.to_le_bytes());
    out.extend(path_id.to_le_bytes());
}

fn clip_asset_bundle(data: &[u8], clips: &[(i64, String)]) -> Result<Vec<u8>, String> {
    let mut source = Cursor { data, pos: 0 };
    let name = source.string()?;
    let preload = (0..source.count()?).map(|_| source.pointer()).collect::<Result<Vec<_>, _>>()?;
    let mut assets: HashMap<i64, (String, usize, usize)> = HashMap::new();
    for _ in 0..source.count()? {
        let (path, first, len, (file_id, path_id)) = (source.string()?, source.count()?, source.count()?, source.pointer()?);
        if file_id == 0 {
            assets.entry(path_id).or_insert((path, first, len));
        }
    }
    source.bytes(20)?;
    let ids: HashSet<i64> = clips.iter().map(|(id, _)| *id).collect();
    let mut new_preload = Vec::new();
    let mut container = Vec::new();
    for (id, clip) in clips {
        let first = new_preload.len();
        let (path, needed) = match assets.get(id) {
            Some((path, first, len)) => (path.clone(), preload.iter().skip(*first).take(*len).copied().collect()),
            None => (format!("{clip}.anim"), Vec::new()),
        };
        new_preload.extend(needed.into_iter().filter(|&(file_id, path_id)| file_id != 0 || ids.contains(&path_id)));
        if !new_preload[first..].contains(&(0, *id)) {
            new_preload.push((0, *id));
        }
        container.push((path, first, new_preload.len() - first, *id));
    }
    let mut out = Vec::new();
    put_string(&mut out, &name);
    out.extend((new_preload.len() as i32).to_le_bytes());
    new_preload.into_iter().for_each(|pointer| put_pointer(&mut out, pointer));
    out.extend((container.len() as i32).to_le_bytes());
    for (path, first, len, id) in container {
        put_string(&mut out, &path);
        out.extend((first as i32).to_le_bytes());
        out.extend((len as i32).to_le_bytes());
        put_pointer(&mut out, (0, id));
    }
    out.extend([0; 20]);
    out.extend(&data[source.pos..]);
    Ok(out)
}

fn write_bundle(source: &BundleFile, nodes: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let mut directory = (nodes.len() as i32).to_be_bytes().to_vec();
    for (name, node) in nodes {
        pad(&mut data, DATA_ALIGN);
        directory.extend((data.len() as i64).to_be_bytes());
        directory.extend((node.len() as i64).to_be_bytes());
        directory.extend(SERIALIZED_NODE.to_be_bytes());
        directory.extend(name.as_bytes());
        directory.push(0);
        data.extend(node);
    }
    let mut info = vec![0; 16];
    let mut body: Vec<u8> = Vec::new();
    info.extend((data.len().div_ceil(BLOCK_SIZE) as i32).to_be_bytes());
    for block in data.chunks(BLOCK_SIZE) {
        let packed = lz4_flex::block::compress(block);
        let (stored, flags) = if packed.len() < block.len() { (packed.as_slice(), LZ4) } else { (block, 0) };
        info.extend((block.len() as u32).to_be_bytes());
        info.extend((stored.len() as u32).to_be_bytes());
        info.extend(flags.to_be_bytes());
        body.extend(stored);
    }
    info.extend(directory);
    let packed_info = lz4_flex::block::compress(&info);
    let mut reader = Reader { data: source.source.clone(), pos: 0, endian: Endian::Big, unity_version: source.engine_version.clone() };
    if reader.read_string_null() != "UnityFS" {
        return Err("only UnityFS bundles can be rewritten".to_string());
    }
    let version = reader.read_u32();
    reader.read_string_null();
    reader.read_string_null();
    let mut out = source.source[..reader.pos].to_vec();
    let size_at = out.len();
    out.extend([0; 8]);
    out.extend((packed_info.len() as u32).to_be_bytes());
    out.extend((info.len() as u32).to_be_bytes());
    out.extend((DIRECTORY_COMBINED | u32::from(LZ4)).to_be_bytes());
    if BundleFile::has_aligned_header(version, &source.engine_version) {
        pad(&mut out, 16);
    }
    out.extend(packed_info);
    out.extend(body);
    let size = out.len() as i64;
    out[size_at..size_at + 8].copy_from_slice(&size.to_be_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, tail: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        put_string(&mut out, name);
        out.extend(tail);
        out
    }

    fn serialized(version: u32, objects: &[(i64, i32, Vec<u8>)]) -> Vec<u8> {
        let large = version >= LARGE_FILE_FORMAT;
        let mut out = vec![0; if large { 48 } else { 20 }];
        out[8..12].copy_from_slice(&version.to_be_bytes());
        out.extend(b"2019.4.29f1\0");
        out.extend(19i32.to_le_bytes());
        out.push(0);
        out.extend(2i32.to_le_bytes());
        for class_id in [1i32, ANIMATION_CLIP] {
            out.extend(class_id.to_le_bytes());
            out.push(0);
            out.extend((-1i16).to_le_bytes());
            out.extend([7; 16]);
        }
        let start = out.len();
        let mut tail = 0i32.to_le_bytes().to_vec();
        tail.extend(1i32.to_le_bytes());
        tail.push(0);
        tail.extend([0; 20]);
        tail.extend(b"archive:/CAB-other/CAB-other\0");
        if version >= 20 {
            tail.extend(0i32.to_le_bytes());
        }
        tail.push(0);
        let metadata_end = start + tail.len();
        out.extend(tail);
        let table = ObjectTable { start, end: start, metadata_end, type_indices: Vec::new() };
        let objects: Vec<KeptObject> = objects.iter().map(|(path_id, type_index, data)| KeptObject { path_id: *path_id, type_index: *type_index, data: data.clone() }).collect();
        write_file(&out, version, &table, &objects)
    }

    fn source(header: &str) -> BundleFile {
        let mut out = b"UnityFS\0".to_vec();
        out.extend(6u32.to_be_bytes());
        out.extend(b"5.x.x\0");
        out.extend(header.as_bytes());
        out.push(0);
        BundleFile::for_header(out.into(), header.parse().unwrap())
    }

    #[test]
    fn only_wanted_clips_are_kept_unchanged() {
        for (version, unity) in [(21, "2019.4.29f1"), (21, "2019.4.1f1"), (22, "2021.3.5f1")] {
            let idle = named("Idle", &[1; 300_000]);
            let objects = [(-5, 1, idle.clone()), (3, 0, vec![9; 40]), (8, 1, named("Recorded", &[2; 5]))];
            let bundle = source(unity);
            let clips = clip_file(serialized(version, &objects), &bundle, &|name: &str| name != "Recorded").unwrap().unwrap();
            let written = write_bundle(&bundle, &[(renamed("CAB-a"), clips)]).unwrap();
            assert!(written.len() < idle.len());
            let read = BundleFile::open(written.into()).unwrap();
            assert_eq!(read.nodes[0].name, renamed("CAB-a"));
            let file = SerializedFile::read(&mut Reader::new(read.read_node(0).unwrap(), read.engine_version.clone()));
            assert_eq!(file.objects.iter().map(|o| (o.path_id, o.class_id)).collect::<Vec<_>>(), [(-5, ANIMATION_CLIP)]);
            let o = &file.objects[0];
            assert_eq!(file.data[o.byte_start..o.byte_start + o.byte_size], idle);
            assert_eq!(file.externals[0].path_name, "archive:/CAB-other/CAB-other");
        }
    }

    #[test]
    fn files_without_wanted_clips_give_nothing() {
        let objects = [(1, 0, vec![0; 8]), (2, 1, named("Recorded", &[]))];
        assert!(clip_file(serialized(21, &objects), &source("2019.4.29f1"), &|name: &str| name != "Recorded").unwrap().is_none());
    }

    #[test]
    fn the_asset_bundle_lists_only_the_clips() {
        let mut data = Vec::new();
        put_string(&mut data, "bundle");
        data.extend(3i32.to_le_bytes());
        [(0, 1), (0, 2), (4, 9)].into_iter().for_each(|p| put_pointer(&mut data, p));
        data.extend(1i32.to_le_bytes());
        put_string(&mut data, "assets/walk.anim");
        data.extend(0i32.to_le_bytes());
        data.extend(3i32.to_le_bytes());
        put_pointer(&mut data, (0, 2));
        data.extend([5; 20]);
        data.extend(b"tail");
        let out = clip_asset_bundle(&data, &[(2, "walk".to_string()), (7, "run".to_string())]).unwrap();
        let mut read = Cursor { data: &out, pos: 0 };
        assert_eq!(read.string().unwrap(), "bundle");
        let preload: Vec<_> = (0..read.count().unwrap()).map(|_| read.pointer().unwrap()).collect();
        assert_eq!(preload, [(0, 2), (4, 9), (0, 7)]);
        let assets: Vec<_> = (0..read.count().unwrap()).map(|_| (read.string().unwrap(), read.int().unwrap(), read.int().unwrap(), read.pointer().unwrap())).collect();
        assert_eq!(assets, [("assets/walk.anim".to_string(), 0, 2, (0, 2)), ("run.anim".to_string(), 2, 1, (0, 7))]);
        assert_eq!(read.bytes(20).unwrap(), [0; 20]);
        assert_eq!(&out[read.pos..], b"tail");
    }
}
