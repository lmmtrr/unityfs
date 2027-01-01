use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use crate::reader::{ByteSource, Endian, Reader};
use crate::unity_version::{UnityVersion, UnityVersionType};
use crate::unitycn::Decryptor;

const LZ4_MAX_RATIO: usize = 255;

pub struct Bundle {
    pub engine_version: UnityVersion,
    pub files: Vec<BundleEntry>,
}

pub struct BundleEntry {
    pub name: String,
    pub data: Vec<u8>,
}

impl Bundle {
    pub fn read(reader: &mut Reader) -> Result<Self, String> {
        let bundle = BundleFile::open(reader.data.clone())?;
        let mut files = Vec::with_capacity(bundle.nodes.len());
        for i in 0..bundle.nodes.len() {
            files.push(BundleEntry {
                name: bundle.nodes[i].name.clone(),
                data: bundle.read_node(i)?,
            });
        }
        Ok(Self { engine_version: bundle.engine_version, files })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StorageBlock {
    pub uncompressed_size: u32,
    pub compressed_size: u32,
    pub flags: u16,
    pub uncompressed_offset: u64,
    pub compressed_offset: u64,
}

#[derive(Clone, Debug)]
pub struct BundleNode {
    pub offset: u64,
    pub size: u64,
    pub flags: u32,
    pub name: String,
}

impl BundleNode {
    pub fn is_raw_stream(&self) -> bool {
        self.name.ends_with(".resS") || self.name.ends_with(".resource")
    }
}

fn layout_candidates(version: u32) -> Vec<(u16, u16, u16)> {
    let common: &[(u16, u16, u16)] = if version >= 7 { &[(2020, 3, 34), (2020, 3, 0)] } else { &[(2019, 4, 0), (2019, 4, 15), (2020, 3, 34)] };
    let assumed = crate::version_detect::assumed_version().map(|v| (v.major(), v.minor(), v.patch()));
    assumed.into_iter().chain(common.iter().copied()).collect()
}

pub struct BundleFile {
    pub source: ByteSource,
    pub engine_version: UnityVersion,
    pub blocks: Vec<StorageBlock>,
    pub nodes: Vec<BundleNode>,
    cache: Mutex<HashMap<usize, Arc<Vec<u8>>>>,
    decryptor: Option<Decryptor>,
}

impl BundleFile {
    pub fn open(source: ByteSource) -> Result<Self, String> {
        let mut reader = Reader {
            data: source.clone(),
            pos: 0,
            endian: Endian::Big,
            unity_version: UnityVersion::default(),
        };
        let signature = reader.read_string_null();
        if !matches!(signature.as_str(), "UnityFS" | "UnityWeb" | "UnityRaw") {
            return Err("Invalid bundle signature".to_string());
        }
        let version = reader.read_u32();
        let _version_player = reader.read_string_null();
        let engine_version_str = reader.read_string_null();
        let engine_version = engine_version_str.parse::<UnityVersion>().unwrap_or_default();
        if signature != "UnityFS" && version != 6 {
            return Self::open_web_raw(source, reader, signature == "UnityWeb", version, engine_version);
        }
        if !engine_version.is_empty() {
            return Self::open_blocks(source, reader, signature != "UnityFS", version, engine_version);
        }
        let mut error: Option<String> = None;
        for (major, minor, patch) in layout_candidates(version) {
            let attempt = Reader { data: source.clone(), pos: reader.pos, endian: Endian::Big, unity_version: UnityVersion::default() };
            let layout = UnityVersion::new(major, minor, patch, UnityVersionType::Final, 1);
            match Self::open_blocks(source.clone(), attempt, signature != "UnityFS", version, layout) {
                Ok(mut bundle) if bundle.is_consistent() => {
                    bundle.engine_version = UnityVersion::default();
                    return Ok(bundle);
                }
                Ok(_) => {
                    error.get_or_insert_with(|| "Invalid bundle node table".to_string());
                }
                Err(e) if error.is_none() || crate::unitycn::is_key_error(&e) => error = Some(e),
                Err(_) => {}
            }
        }
        Err(error.unwrap_or_default())
    }

    pub(crate) fn has_aligned_header(version: u32, engine_version: &UnityVersion) -> bool {
        version >= 7 || (engine_version.major() == 2019 && *engine_version >= (2019, 4, 15))
    }

    #[cfg(test)]
    pub(crate) fn for_header(source: ByteSource, engine_version: UnityVersion) -> Self {
        Self { source, engine_version, blocks: Vec::new(), nodes: Vec::new(), cache: Mutex::new(HashMap::new()), decryptor: None }
    }

    fn is_consistent(&self) -> bool {
        let size: u64 = self.blocks.iter().map(|b| b.uncompressed_size as u64).sum();
        !self.nodes.is_empty() && self.nodes.iter().all(|n| n.offset.checked_add(n.size).is_some_and(|end| end <= size))
    }

    fn open_blocks(source: ByteSource, mut reader: Reader, has_padding_byte: bool, version: u32, engine_version: UnityVersion) -> Result<Self, String> {
        let total_size = reader.read_i64();
        let compressed_size = reader.read_u32();
        let uncompressed_size = reader.read_u32();
        let flags = reader.read_u32();
        if has_padding_byte {
            reader.read_u8();
        }
        let is_old_dataflags = engine_version.major() < 2020
            || (engine_version.major() == 2020 && engine_version < (2020, 3, 34))
            || (engine_version.major() == 2021 && engine_version < (2021, 3, 2))
            || (engine_version.major() == 2022 && engine_version < (2022, 1, 1));
        let encrypted = flags & (if is_old_dataflags { 0x200 } else { 0x1400 }) != 0;
        let decryptor = if encrypted { Some(Decryptor::read(&mut reader)?) } else { None };
        if Self::has_aligned_header(version, &engine_version) {
            reader.align(16);
        }
        let info_at_end = flags & 0x80 != 0;
        let info_pos = if info_at_end {
            (total_size as usize).saturating_sub(compressed_size as usize)
        } else {
            reader.pos
        };
        let header_end = reader.pos;
        let info_end = info_pos.checked_add(compressed_size as usize).filter(|&e| e <= source.len()).ok_or("Truncated bundle: blocks info out of range")?;
        let blocks_info_data = &source[info_pos..info_end];
        let need_padding = !is_old_dataflags && (flags & 0x200 != 0);
        let mut data_start = if info_at_end { header_end } else { info_end };
        if need_padding {
            data_start = (data_start + 15) & !15;
        }
        let info = decrypt_and_decompress(decryptor.as_ref(), blocks_info_data, flags as u16, 0, uncompressed_size as usize)
            .map_err(|e| format!("blocks info: {}", e))?;
        let mut br = Reader::new(info, engine_version.clone());
        br.endian = Endian::Big;
        let _hash = br.read_bytes(16);
        let block_count = br.read_i32().max(0) as usize;
        if block_count > br.data.len().saturating_sub(br.pos) / 10 {
            return Err("Truncated bundle: block table out of range".to_string());
        }
        let mut blocks = Vec::with_capacity(block_count);
        let (mut upos, mut cpos) = (0u64, data_start as u64);
        for _ in 0..block_count {
            let u = br.read_u32();
            let c = br.read_u32();
            let f = br.read_u16();
            blocks.push(StorageBlock {
                uncompressed_size: u,
                compressed_size: c,
                flags: f,
                uncompressed_offset: upos,
                compressed_offset: cpos,
            });
            upos += u as u64;
            cpos += c as u64;
        }
        if cpos as usize > source.len() {
            return Err("Truncated bundle: block data out of range".to_string());
        }
        let node_count = br.read_i32().max(0) as usize;
        if node_count > br.data.len().saturating_sub(br.pos) / 21 {
            return Err("Truncated bundle: node table out of range".to_string());
        }
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            nodes.push(BundleNode {
                offset: br.read_i64() as u64,
                size: br.read_i64() as u64,
                flags: br.read_u32(),
                name: br.read_string_null(),
            });
        }
        Ok(Self { source, engine_version, blocks, nodes, cache: Mutex::new(HashMap::new()), decryptor })
    }

    fn open_web_raw(source: ByteSource, mut reader: Reader, compressed: bool, version: u32, engine_version: UnityVersion) -> Result<Self, String> {
        if version >= 4 {
            reader.read_bytes(16);
            reader.read_u32();
        }
        reader.read_u32();
        let header_size = reader.read_u32() as usize;
        reader.read_u32();
        let level_count = reader.read_i32().max(1) as usize;
        reader.pos = reader.pos.saturating_add(8 * (level_count - 1));
        let compressed_size = reader.read_u32() as usize;
        let end = header_size.checked_add(compressed_size).filter(|&e| e <= source.len()).ok_or("Truncated bundle: data out of range")?;
        let (data, start): (ByteSource, usize) = if compressed {
            let mut out = Vec::new();
            let limit = crate::pressure::room().min(256 * 1024 * 1024) as u64;
            let mut limited = std::io::Cursor::new(&source[header_size..end]);
            let mut capped = LimitedVec { buf: &mut out, limit };
            lzma_rs::lzma_decompress(&mut limited, &mut capped).map_err(|e| format!("LZMA: {}", e))?;
            (out.into(), 0)
        } else {
            (source.clone(), header_size)
        };
        let size = if compressed { data.len() } else { compressed_size };
        let mut directory = Reader { data: data.clone(), pos: start, endian: Endian::Big, unity_version: engine_version.clone() };
        let node_count = directory.read_i32().max(0) as usize;
        if node_count > size / 9 {
            return Err("Truncated bundle: node table out of range".to_string());
        }
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            let name = directory.read_string_null();
            let offset = directory.read_u32() as u64;
            let node_size = directory.read_u32() as u64;
            nodes.push(BundleNode { offset, size: node_size, flags: 0, name });
        }
        let block = StorageBlock { uncompressed_size: size as u32, compressed_size: size as u32, flags: 0, uncompressed_offset: 0, compressed_offset: start as u64 };
        Ok(Self { source: data, engine_version, blocks: vec![block], nodes, cache: Mutex::new(HashMap::new()), decryptor: None })
    }

    pub fn open_path<P: AsRef<std::path::Path>>(path: P) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mmap = unsafe { memmap2::Mmap::map(&file).map_err(|e| e.to_string())? };
        Self::open(ByteSource::Mmap(Arc::new(mmap)))
    }

    fn block_data(&self, index: usize) -> Result<Arc<Vec<u8>>, String> {
        if let Some(b) = self.cache.lock().unwrap().get(&index) {
            return Ok(b.clone());
        }
        let b = &self.blocks[index];
        let start = b.compressed_offset as usize;
        let raw = &self.source[start..start + b.compressed_size as usize];
        let data = Arc::new(
            decrypt_and_decompress(self.decryptor.as_ref(), raw, b.flags, index, b.uncompressed_size as usize)
                .map_err(|e| format!("block {}: {}", index, e))?,
        );
        self.cache.lock().unwrap().insert(index, data.clone());
        Ok(data)
    }

    pub fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, String> {
        self.read_range_with(offset, len, true)
    }

    fn read_range_with(&self, offset: u64, len: u64, cache: bool) -> Result<Vec<u8>, String> {
        let total = self.blocks.last().map_or(0, |b| b.uncompressed_offset + b.uncompressed_size as u64);
        let end = offset.checked_add(len).filter(|&e| e <= total).ok_or_else(|| format!("range {}+{} out of bundle data", offset, len))?;
        let mut out = Vec::new();
        reserve(&mut out, len)?;
        let first = self.blocks.partition_point(|b| b.uncompressed_offset + b.uncompressed_size as u64 <= offset);
        for i in first..self.blocks.len() {
            let b = self.blocks[i];
            if b.uncompressed_offset >= end {
                break;
            }
            let lo = offset.saturating_sub(b.uncompressed_offset) as usize;
            let hi = (end - b.uncompressed_offset).min(b.uncompressed_size as u64) as usize;
            if b.flags & 0x3F == 0 {
                let s = b.compressed_offset as usize;
                out.extend_from_slice(self.source.get(s + lo..s + hi).ok_or_else(|| format!("block {} out of bundle data", i))?);
            } else if !cache && lo == 0 && hi == b.uncompressed_size as usize && self.decompress_into(i, &mut out)? {
            } else {
                out.extend_from_slice(self.block_data(i)?.get(lo..hi).ok_or_else(|| format!("block {} shorter than declared", i))?);
            }
        }
        if out.len() as u64 != len {
            return Err(format!("range {}+{} out of bundle data", offset, len));
        }
        Ok(out)
    }

    fn decompress_into(&self, index: usize, out: &mut Vec<u8>) -> Result<bool, String> {
        let b = &self.blocks[index];
        let encrypted = self.decryptor.is_some() && b.flags & 0x100 != 0;
        if encrypted || !matches!(b.flags & 0x3F, 2 | 3) || self.cache.lock().unwrap().contains_key(&index) {
            return Ok(false);
        }
        let start = b.compressed_offset as usize;
        let raw = self.source.get(start..start + b.compressed_size as usize).ok_or_else(|| format!("block {} out of bundle data", index))?;
        check_lz4_size(raw, b.uncompressed_size as usize).map_err(|e| format!("block {}: {}", index, e))?;
        let at = out.len();
        out.resize(at + b.uncompressed_size as usize, 0);
        match lz4_flex::block::decompress_into(raw, &mut out[at..]) {
            Ok(n) if n == b.uncompressed_size as usize => Ok(true),
            Ok(n) => Err(format!("block {}: LZ4: {} bytes, expected {}", index, n, b.uncompressed_size)),
            Err(e) => Err(format!("block {}: LZ4: {} (compressed={}, uncompressed={})", index, e, raw.len(), b.uncompressed_size)),
        }
    }

    pub fn read_node(&self, index: usize) -> Result<Vec<u8>, String> {
        let n = &self.nodes[index];
        self.read_range_with(n.offset, n.size, false)
    }

    pub fn read_node_range(&self, index: usize, offset: u64, len: u64) -> Result<Vec<u8>, String> {
        let n = &self.nodes[index];
        let len = len.min(n.size.saturating_sub(offset));
        self.read_range(n.offset.saturating_add(offset), len)
    }

    pub fn stored_range(&self, offset: u64, len: u64) -> std::ops::Range<usize> {
        let end = offset.saturating_add(len);
        let first = self.blocks.partition_point(|b| b.uncompressed_offset + b.uncompressed_size as u64 <= offset);
        let last = self.blocks.partition_point(|b| b.uncompressed_offset < end);
        if first >= last {
            return 0..0;
        }
        let (first, last) = (self.blocks[first], self.blocks[last - 1]);
        let at = |offset: u64| (offset as usize).min(self.source.len());
        at(first.compressed_offset)..at(last.compressed_offset + last.compressed_size as u64)
    }

    pub fn forget_before(&self, offset: u64) {
        self.cache.lock().unwrap().retain(|&i, _| self.blocks[i].uncompressed_offset + self.blocks[i].uncompressed_size as u64 > offset);
    }

    pub fn clear_cache(&self) {
        self.cache.lock().unwrap().clear();
    }
}

fn decrypt_and_decompress(decryptor: Option<&Decryptor>, data: &[u8], flags: u16, index: usize, uncompressed_size: usize) -> Result<Vec<u8>, String> {
    match decryptor.filter(|_| flags & 0x100 != 0 && flags & 0x3F != 0) {
        Some(decryptor) => {
            let mut plain = data.to_vec();
            decryptor.decrypt_block(&mut plain, index);
            decompress_block(&plain, flags, uncompressed_size)
        }
        None => decompress_block(data, flags, uncompressed_size),
    }
}

fn reserve(out: &mut Vec<u8>, size: u64) -> Result<(), String> {
    crate::pressure::allow(size)?;
    usize::try_from(size)
        .ok()
        .and_then(|size| out.try_reserve_exact(size).ok())
        .ok_or_else(|| format!("cannot allocate {} bytes", size))
}

fn check_lz4_size(data: &[u8], uncompressed_size: usize) -> Result<(), String> {
    if uncompressed_size > data.len().saturating_mul(LZ4_MAX_RATIO) {
        return Err(format!("LZ4: declared size is impossible (compressed={}, uncompressed={})", data.len(), uncompressed_size));
    }
    Ok(())
}

pub fn decompress_block(data: &[u8], flags: u16, uncompressed_size: usize) -> Result<Vec<u8>, String> {
    match flags & 0x3F {
        0 => Ok(data.to_vec()),
        1 => decompress_lzma(data, uncompressed_size),
        2 | 3 => {
            check_lz4_size(data, uncompressed_size)?;
            lz4_flex::block::decompress(data, uncompressed_size)
                .map_err(|e| format!("LZ4: {} (compressed={}, uncompressed={})", e, data.len(), uncompressed_size))
        }
        c => Err(format!("unsupported compression type {}", c)),
    }
}

struct LimitedVec<'a> {
    buf: &'a mut Vec<u8>,
    limit: u64,
}

impl std::io::Write for LimitedVec<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if (self.buf.len() as u64).saturating_add(data.len() as u64) > self.limit {
            return Err(std::io::Error::new(std::io::ErrorKind::OutOfMemory, "decompressed size limit exceeded"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn decompress_lzma(data: &[u8], uncompressed_size: usize) -> Result<Vec<u8>, String> {
    if data.len() < 5 {
        return Err("LZMA: data too short".to_string());
    }
    let opts = lzma_rs::decompress::Options {
        unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(uncompressed_size as u64)),
        ..Default::default()
    };
    let mut out = Vec::new();
    reserve(&mut out, uncompressed_size as u64).map_err(|e| format!("LZMA: {}", e))?;
    lzma_rs::lzma_decompress_with_options(&mut &data[..], &mut out, &opts)
        .map_err(|e| format!("LZMA: {}", e))?;
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn bundle_of(nodes: &[(&str, &[u8])], flags: u16) -> BundleFile {
        let plain: Vec<u8> = nodes.iter().flat_map(|(_, data)| data.iter().copied()).collect();
        let packed = lz4_flex::block::compress(&plain);
        let mut made = bundle(&[(plain.len() as u32, flags, &packed)], plain.len() as u64);
        let mut offset = 0;
        made.nodes = nodes
            .iter()
            .map(|(name, data)| {
                let node = BundleNode { offset, size: data.len() as u64, flags: 0, name: name.to_string() };
                offset += node.size;
                node
            })
            .collect();
        made
    }

    fn bundle(blocks: &[(u32, u16, &[u8])], node_size: u64) -> BundleFile {
        let mut info = vec![0; 16];
        info.extend((blocks.len() as i32).to_be_bytes());
        for (uncompressed_size, flags, data) in blocks {
            info.extend(uncompressed_size.to_be_bytes());
            info.extend((data.len() as u32).to_be_bytes());
            info.extend(flags.to_be_bytes());
        }
        info.extend(1i32.to_be_bytes());
        info.extend(0i64.to_be_bytes());
        info.extend(node_size.to_be_bytes());
        info.extend(0u32.to_be_bytes());
        info.extend(b"a\0");
        let mut file = b"UnityFS\0".to_vec();
        file.extend(6u32.to_be_bytes());
        file.extend(b"5.x.x\x002019.4.0f1\0");
        file.extend(0i64.to_be_bytes());
        file.extend((info.len() as u32).to_be_bytes());
        file.extend((info.len() as u32).to_be_bytes());
        file.extend(0u32.to_be_bytes());
        file.extend(info);
        for (_, _, data) in blocks {
            file.extend(*data);
        }
        BundleFile::open(file.into()).unwrap()
    }

    #[test]
    fn reads_stored_and_lz4_blocks() {
        let plain = vec![7; 100_000];
        let packed = lz4_flex::block::compress(&plain);
        let bundle = bundle(&[(3, 0, b"abc"), (plain.len() as u32, 3, &packed)], 3 + plain.len() as u64);
        let expected = [b"abc".as_slice(), &plain].concat();
        assert_eq!(bundle.read_node(0).unwrap(), expected);
        assert_eq!(bundle.read_node_range(0, 0, u64::MAX).unwrap(), expected);
    }

    #[test]
    fn huge_declared_node_is_an_error() {
        let blocks = vec![(u32::MAX, 0, [].as_slice()); 100_000];
        let size = blocks.len() as u64 * u32::MAX as u64;
        let bundle = bundle(&blocks, size);
        assert!(bundle.read_node(0).is_err());
        assert!(bundle.read_node_range(0, 0, size).is_err());
    }

    #[test]
    fn impossible_lz4_size_is_an_error() {
        let bundle = bundle(&[(100_000, 3, &[0; 4])], 100_000);
        assert!(bundle.read_node(0).unwrap_err().contains("declared size is impossible"));
        assert!(bundle.read_node_range(0, 0, 10).unwrap_err().contains("declared size is impossible"));
    }
}
