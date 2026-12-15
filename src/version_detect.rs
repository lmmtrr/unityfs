use std::collections::HashMap;
use std::sync::RwLock;
use once_cell::sync::Lazy;
use crate::unity_version::{UnityVersion, UnityVersionType};

static DATA: &[u8] = include_bytes!("type_hashes.bin");

const VERSION_SIZE: usize = 6;

const ENTRY_SIZE: usize = 16;

const LONG_TERM_MINORS: [(u16, u16); 7] = [(2017, 4), (2018, 4), (2019, 4), (2020, 3), (2021, 3), (2022, 3), (6000, 0)];

static ASSUMED: RwLock<Option<UnityVersion>> = RwLock::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionOrigin {
    File,
    Assumed,
    Detected,
    Guessed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detection {
    pub version: UnityVersion,
    pub oldest: UnityVersion,
    pub newest: UnityVersion,
    pub matched: usize,
}

struct HashTable {
    versions: Vec<UnityVersion>,
    ranges: HashMap<(i32, [u8; 8]), Vec<(usize, usize)>>,
}

static TABLE: Lazy<HashTable> = Lazy::new(|| {
    let count = |at: usize| u32::from_le_bytes(DATA[at..at + 4].try_into().unwrap()) as usize;
    let (version_bytes, entry_bytes) = DATA[8..].split_at(count(0) * VERSION_SIZE);
    let versions = version_bytes
        .chunks_exact(VERSION_SIZE)
        .map(|v| UnityVersion::new(u16::from_le_bytes([v[0], v[1]]), v[2] as u16, v[3] as u16, version_type(v[4]), v[5]))
        .collect();
    let mut ranges: HashMap<(i32, [u8; 8]), Vec<(usize, usize)>> = HashMap::new();
    for e in entry_bytes[..count(4) * ENTRY_SIZE].chunks_exact(ENTRY_SIZE) {
        let index = |at: usize| u16::from_le_bytes([e[at], e[at + 1]]) as usize;
        let key = (i32::from_le_bytes(e[..4].try_into().unwrap()), e[4..12].try_into().unwrap());
        ranges.entry(key).or_default().push((index(12), index(14)));
    }
    HashTable { versions, ranges }
});

fn version_type(value: u8) -> UnityVersionType {
    match value {
        0 => UnityVersionType::Alpha,
        1 => UnityVersionType::Beta,
        2 => UnityVersionType::China,
        4 => UnityVersionType::Patch,
        5 => UnityVersionType::Experimental,
        _ => UnityVersionType::Final,
    }
}

pub fn set_assumed_version(version: Option<UnityVersion>) {
    *ASSUMED.write().unwrap() = version.filter(|v| !v.is_empty());
}

pub fn assumed_version() -> Option<UnityVersion> {
    *ASSUMED.read().unwrap()
}

fn fits_format(version: &UnityVersion, format: u32) -> bool {
    match format {
        0..=14 => *version < (5, 5),
        15..=17 => *version >= (5, 0) && *version < (2019, 1),
        18..=21 => *version >= (2019, 1) && *version <= (2020, 1),
        22.. => *version >= (2020, 1),
    }
}

pub fn detect(hashes: &[(i32, [u8; 16])], format: u32) -> Option<Detection> {
    let table = &*TABLE;
    let mut scores = vec![0usize; table.versions.len()];
    for (class_id, hash) in hashes {
        for &(first, last) in table.ranges.get(&(*class_id, hash[..8].try_into().unwrap())).into_iter().flatten() {
            scores[first..=last].iter_mut().for_each(|s| *s += 1);
        }
    }
    let matched = *scores.iter().max()?;
    if matched == 0 {
        return None;
    }
    let mut best: Vec<usize> = (0..scores.len()).filter(|&i| scores[i] == matched).collect();
    if best.iter().any(|&i| fits_format(&table.versions[i], format)) {
        best.retain(|&i| fits_format(&table.versions[i], format));
    }
    let guess = UnityVersion::guess_from_format(format);
    let origin = table.versions.partition_point(|v| *v < guess);
    let rank = |&i: &usize| {
        let v = &table.versions[i];
        let long_term = LONG_TERM_MINORS.contains(&(v.major(), v.minor()));
        (v.ver_type() != UnityVersionType::Final, !long_term, i.abs_diff(origin))
    };
    let chosen = best.iter().copied().min_by_key(rank)?;
    Some(Detection { version: table.versions[chosen], oldest: table.versions[best[0]], newest: table.versions[best[best.len() - 1]], matched })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hashes_at(version: UnityVersion, classes: &[i32]) -> Vec<(i32, [u8; 16])> {
        let index = TABLE.versions.iter().position(|v| *v == version).unwrap();
        classes
            .iter()
            .map(|class| {
                let hash = TABLE.ranges.iter().find(|((c, _), r)| c == class && r.iter().any(|&(a, b)| (a..=b).contains(&index))).unwrap().0.1;
                let mut full = [0u8; 16];
                full[..8].copy_from_slice(&hash);
                (*class, full)
            })
            .collect()
    }

    fn parse(text: &str) -> UnityVersion {
        text.parse().unwrap()
    }

    #[test]
    fn detected_range_contains_the_real_version() {
        let cases = [("5.6.7f1", 17), ("2017.4.40f1", 17), ("2018.4.36f1", 17), ("2019.4.29f1", 21), ("2020.3.34f1", 22), ("2021.3.5f1", 22), ("2022.3.10f1", 22), ("6000.0.30f1", 22)];
        for (text, format) in cases {
            let version = parse(text);
            let found = detect(&hashes_at(version, &[1, 4, 21, 28, 43, 74, 142, 213]), format).unwrap();
            assert!(found.oldest <= version && version <= found.newest, "{} not in {}..{}", version, found.oldest, found.newest);
            assert_eq!((found.version.major(), found.version.minor()), (version.major(), version.minor()), "{}", version);
        }
    }

    #[test]
    fn modified_types_do_not_block_detection() {
        let mut hashes = hashes_at(parse("2019.4.29f1"), &[1, 21, 28, 43, 74]);
        hashes.push((137, [7; 16]));
        hashes.push((114, [9; 16]));
        let found = detect(&hashes, 21).unwrap();
        assert_eq!((found.version.major(), found.version.minor(), found.matched), (2019, 4, 5));
    }

    #[test]
    fn unknown_hashes_detect_nothing() {
        assert_eq!(detect(&[(28, [1; 16])], 22), None);
        assert_eq!(detect(&[], 22), None);
    }
}
