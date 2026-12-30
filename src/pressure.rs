use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortage {
    Memory,
    Disk,
}

static ROOM: AtomicU64 = AtomicU64::new(u64::MAX);
static MEMORY_LOW: AtomicBool = AtomicBool::new(false);
static DISK_LOW: AtomicBool = AtomicBool::new(false);
static TRIPS: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU8 = AtomicU8::new(0);

fn trip(shortage: Shortage) -> String {
    LAST.store(shortage as u8, Ordering::SeqCst);
    TRIPS.fetch_add(1, Ordering::SeqCst);
    match shortage {
        Shortage::Memory => "not enough memory".to_string(),
        Shortage::Disk => "not enough disk space".to_string(),
    }
}

pub fn set_memory(low: bool, room: u64) {
    ROOM.store(room, Ordering::Relaxed);
    MEMORY_LOW.store(low, Ordering::Relaxed);
}

pub fn set_disk_low(low: bool) {
    DISK_LOW.store(low, Ordering::Relaxed);
}

pub fn is_memory_low() -> bool {
    MEMORY_LOW.load(Ordering::Relaxed)
}

pub fn room() -> u64 {
    ROOM.load(Ordering::Relaxed)
}

pub fn check() -> Result<(), String> {
    if is_memory_low() { Err(trip(Shortage::Memory)) } else { Ok(()) }
}

pub fn check_disk() -> Result<(), String> {
    if DISK_LOW.load(Ordering::Relaxed) { Err(trip(Shortage::Disk)) } else { check() }
}

pub fn allow(size: u64) -> Result<(), String> {
    if size > room() { Err(trip(Shortage::Memory)) } else { Ok(()) }
}

pub fn trips() -> u64 {
    TRIPS.load(Ordering::SeqCst)
}

pub fn tripped_since(before: u64) -> Option<Shortage> {
    (trips() != before).then(|| if LAST.load(Ordering::SeqCst) == Shortage::Disk as u8 { Shortage::Disk } else { Shortage::Memory })
}
