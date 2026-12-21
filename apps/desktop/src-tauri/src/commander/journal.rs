//! The journal of a file being received (ADR-025): beside the partial
//! file, one SHA-256 per chunk once its bytes are on disk. It is what lets
//! a copy resume — on return, every chunk on disk is hashed again and
//! compared, and only what is missing or no longer matches is asked for.
//!
//! Layout (little-endian): `DZJ1`, a version (u8), the file's size (u64),
//! its source's modification time (u64, unix ms), the chunk count (u32),
//! then 32 bytes per chunk — all zero while the chunk is missing.

use super::transfer::CHUNK;
use sha2::{Digest, Sha256};

pub const MAGIC: [u8; 4] = *b"DZJ1";
pub const VERSION: u8 = 1;
/// Where the per-chunk hashes start in the file.
pub const HASHES_AT: usize = 4 + 1 + 8 + 8 + 4;

/// An all-zero hash: the chunk is not on disk (no SHA-256 of real bytes is
/// all zero).
pub const MISSING: [u8; 32] = [0; 32];

/// How many chunks a file of `size` bytes has (none for an empty file).
pub fn chunk_count(size: u64) -> usize {
    size.div_ceil(CHUNK as u64) as usize
}

/// How long chunk `index` of a file of `size` bytes is; 0 past the end.
pub fn chunk_len(size: u64, index: usize) -> usize {
    let start = index as u64 * CHUNK as u64;
    if start >= size {
        return 0;
    }
    (size - start).min(CHUNK as u64) as usize
}

/// Where chunk `index` starts in the file.
pub fn chunk_offset(index: usize) -> u64 {
    index as u64 * CHUNK as u64
}

pub fn digest(data: &[u8]) -> [u8; 32] {
    let hashed = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&hashed);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub size: u64,
    pub mtime_ms: u64,
    pub hashes: Vec<[u8; 32]>,
}

impl Journal {
    pub fn new(size: u64, mtime_ms: u64) -> Self {
        Self {
            size,
            mtime_ms,
            hashes: vec![MISSING; chunk_count(size)],
        }
    }

    /// Whether the journal is of a file with this size and this
    /// modification time — the same file, as far as Windows tells.
    pub fn matches(&self, size: u64, mtime_ms: u64) -> bool {
        self.size == size && self.mtime_ms == mtime_ms
    }

    pub fn has(&self, index: usize) -> bool {
        self.hashes.get(index).is_some_and(|hash| *hash != MISSING)
    }

    /// Notes a chunk; `false` when there is no such chunk or it was noted
    /// already.
    pub fn mark(&mut self, index: usize, hash: [u8; 32]) -> bool {
        match self.hashes.get_mut(index) {
            Some(slot) if *slot == MISSING && hash != MISSING => {
                *slot = hash;
                true
            }
            _ => false,
        }
    }

    /// Forgets a chunk (its bytes no longer match).
    pub fn clear(&mut self, index: usize) {
        if let Some(slot) = self.hashes.get_mut(index) {
            *slot = MISSING;
        }
    }

    /// The chunks still to be received, in order.
    pub fn missing(&self) -> Vec<usize> {
        (0..self.hashes.len())
            .filter(|index| !self.has(*index))
            .collect()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HASHES_AT + 32 * self.hashes.len());
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.mtime_ms.to_le_bytes());
        out.extend_from_slice(&(self.hashes.len() as u32).to_le_bytes());
        for hash in &self.hashes {
            out.extend_from_slice(hash);
        }
        out
    }

    /// The journal in `bytes`; `None` when it is not one whole.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HASHES_AT || bytes[..4] != MAGIC || bytes[4] != VERSION {
            return None;
        }
        let field = |at: usize| -> u64 {
            u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
        };
        let size = field(5);
        let mtime_ms = field(13);
        let count = u32::from_le_bytes(bytes[21..25].try_into().expect("four bytes")) as usize;
        if count != chunk_count(size) || bytes.len() != HASHES_AT + 32 * count {
            return None;
        }
        let hashes = (0..count)
            .map(|index| {
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&bytes[HASHES_AT + 32 * index..HASHES_AT + 32 * (index + 1)]);
                hash
            })
            .collect();
        Some(Self {
            size,
            mtime_ms,
            hashes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_round_trips() {
        let mut journal = Journal::new(2 * CHUNK as u64 + 5, 1_600_000_000_000);
        assert_eq!(journal.hashes.len(), 3);
        assert_eq!(journal.missing(), vec![0, 1, 2]);
        assert!(journal.mark(1, [7; 32]));
        assert!(!journal.mark(1, [9; 32]), "a chunk is noted once");
        assert!(!journal.mark(1, MISSING));
        assert!(!journal.mark(3, [7; 32]), "no chunk past the end");
        let back = Journal::decode(&journal.encode()).expect("decoded");
        assert_eq!(back, journal);
        assert_eq!(back.missing(), vec![0, 2]);
        assert!(back.matches(2 * CHUNK as u64 + 5, 1_600_000_000_000));
        assert!(!back.matches(2 * CHUNK as u64 + 6, 1_600_000_000_000));
        assert!(!back.matches(2 * CHUNK as u64 + 5, 1_600_000_000_001));
        journal.clear(1);
        assert_eq!(journal.missing(), vec![0, 1, 2]);
    }

    #[test]
    fn chunk_sizes() {
        assert_eq!(chunk_count(0), 0);
        assert_eq!(chunk_count(1), 1);
        assert_eq!(chunk_count(CHUNK as u64), 1);
        assert_eq!(chunk_count(CHUNK as u64 + 1), 2);
        assert_eq!(chunk_len(3, 0), 3);
        assert_eq!(chunk_len(CHUNK as u64 * 2 + 3, 2), 3);
        assert_eq!(chunk_len(CHUNK as u64 * 2 + 3, 3), 0);
        assert_eq!(chunk_offset(2), 2 * CHUNK as u64);
        assert_eq!(Journal::new(0, 0).encode().len(), HASHES_AT);
    }

    #[test]
    fn a_damaged_or_foreign_journal_is_not_one() {
        let journal = Journal::new(CHUNK as u64 + 1, 5);
        let good = journal.encode();
        assert!(Journal::decode(&good).is_some());
        assert!(
            Journal::decode(&good[..good.len() - 1]).is_none(),
            "cut short"
        );
        assert!(
            Journal::decode(&good[..HASHES_AT]).is_none(),
            "the hashes missing"
        );
        let mut bytes = good.clone();
        bytes[0] = b'X';
        assert!(Journal::decode(&bytes).is_none(), "another magic");
        let mut bytes = good.clone();
        bytes[4] = 2;
        assert!(Journal::decode(&bytes).is_none(), "another version");
        let mut bytes = good.clone();
        bytes[21..25].copy_from_slice(&9u32.to_le_bytes());
        assert!(
            Journal::decode(&bytes).is_none(),
            "a count that does not fit the size"
        );
        let mut bytes = good.clone();
        bytes.extend_from_slice(&[0; 32]);
        assert!(Journal::decode(&bytes).is_none(), "too long");
        assert!(Journal::decode(&[]).is_none());
    }
}
