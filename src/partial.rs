use std::path::Path;

use crate::assets::AssetManager;
use crate::bundle::BundleFile;
use crate::container::FileKind;
use crate::metadata::Metadata;
use crate::objectreader::ObjectReader;
use crate::reader::{ByteSource, Endian, Reader};
use crate::serializedfile::SerializedFile;

const LARGE_BUNDLE: u64 = 256 << 20;
const COMPRESSION: u16 = 0x3F;
const LZMA: u16 = 1;
const HEAD: u64 = 256;

fn open_large(source: &ByteSource) -> Option<BundleFile> {
    if !crate::extractor::is_unity_bundle(source) {
        return None;
    }
    let bundle = BundleFile::open(source.clone()).ok()?;
    (bundle.blocks.iter().map(|b| b.uncompressed_size as u64).sum::<u64>() >= LARGE_BUNDLE).then_some(bundle)
}

impl AssetManager {
    pub(crate) fn open_streaming(source: &ByteSource) -> Result<Option<Self>, String> {
        let Some(bundle) = open_large(source) else { return Ok(None) };
        Self::from_streaming(bundle)
    }

    fn from_streaming(bundle: BundleFile) -> Result<Option<Self>, String> {
        if bundle.blocks.iter().any(|b| b.flags & COMPRESSION == LZMA) {
            return Ok(None);
        }
        let mut nodes = Vec::new();
        for (i, node) in bundle.nodes.iter().enumerate().filter(|(_, n)| !n.is_raw_stream()) {
            match crate::container::kind_of(&bundle.read_node_range(i, 0, HEAD)?, node.size, &node.name) {
                FileKind::Bundle | FileKind::Web => return Ok(None),
                FileKind::Assets => nodes.push(i),
                FileKind::Raw => {}
            }
        }
        bundle.clear_cache();
        let mut manager = Self::new();
        for i in nodes {
            let mut reader = Reader { data: bundle.read_node(i)?.into(), pos: 0, endian: Endian::Big, unity_version: bundle.engine_version.clone() };
            manager.add_file(bundle.nodes[i].name.clone(), SerializedFile::read(&mut reader));
        }
        manager.streams.push(bundle.into());
        Ok(Some(manager))
    }

    pub fn open_classes(path: &Path, classes: &[i32]) -> Result<Self, String> {
        if crate::prefab::split_path(path).is_some() || open_large(&crate::assets::map_file(path)?).is_none() {
            return Self::open_path(path);
        }
        Metadata::open(path)?.keep_classes(classes).into_assets()
    }

    pub fn open_numbered(path: &Path, classes: &[i32]) -> Result<Self, String> {
        if crate::prefab::split_path(path).is_some() || !crate::player::is_player_data(path) {
            return Self::open_classes(path, classes);
        }
        Metadata::open(path)?.numbered().keep_classes(classes).into_assets()
    }
}

impl Metadata {
    fn keep_classes(mut self, classes: &[i32]) -> Self {
        for entry in &mut self.files {
            let kept = entry.file.objects.iter().filter(|o| classes.contains(&o.class_id));
            let objects = kept.map(|o| ObjectReader { serialized_type: o.serialized_type.clone(), ..*o }).collect();
            entry.file = entry.file.with_objects(ByteSource::from(Vec::new()), objects);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::tests::bundle_of;

    #[test]
    fn resources_of_a_streaming_bundle_are_read_on_demand() {
        let manager = AssetManager::from_streaming(bundle_of(&[("a.assets.resS", b"0123456789")], 3)).unwrap().unwrap();
        assert!(manager.raw_files.is_empty());
        assert_eq!(manager.resource_slice("archive:/x/a.assets.resS", 2, 3).as_deref(), Some(&b"234"[..]));
        assert_eq!(manager.resource_slice("a.assets.resS", 8, 5), None);
        assert_eq!(manager.resource_slice("b.resS", 0, 1), None);
    }

    #[test]
    fn bundles_in_one_lzma_block_are_not_streamed() {
        let mut bundle = bundle_of(&[("a.assets.resS", b"0123456789")], 3);
        bundle.blocks[0].flags = LZMA;
        assert!(AssetManager::from_streaming(bundle).unwrap().is_none());
    }
}
