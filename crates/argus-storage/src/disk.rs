//! On-disk content-addressed storage (CAS).
//!
//! The reference [`ContentStore`](crate::cas::ContentStore) keeps blobs in a
//! `BTreeMap`; a real node must survive a restart, so this module adds the
//! disk-backed form — same contract (**reads are verified against the
//! requested hash**), plus the durability the in-memory version cannot offer.
//!
//! ```text
//! <root>/
//!   manifest              # header + one "<hex> <size>" line per blob
//!   blobs/<aa>/<hex>      # shard = first byte of the hash, file = full hex
//!   tmp/                  # staging area for atomic writes
//! ```
//!
//! Blobs are fanned out into 256 shard directories so no single directory grows
//! unbounded. Two rules make writes **crash-safe**:
//!
//! 1. **Atomic write** — bytes go to a temp file, are flushed to disk
//!    (`sync_all`), then `rename`d into place. `rename` is atomic, so a reader
//!    sees either the old file or the complete new one, never a torn write.
//! 2. **Blob before manifest** — the blob lands first; only then is the
//!    manifest rewritten (itself via an atomic replace). A crash between the
//!    two leaves at most an *orphan blob*, which [`DiskStore::rebuild`]
//!    recovers by scanning — never a manifest entry pointing at missing bytes.
//!
//! Losing the manifest is therefore safe: if it is absent or unreadable the
//! store rebuilds the index from the blob tree on [`DiskStore::open`].

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use argus_core::crypto::Hash;
use argus_core::{ArgusError, Result};

/// Manifest filename at the store root.
const MANIFEST: &str = "manifest";
/// Subdirectory holding the sharded blob tree.
const BLOBS: &str = "blobs";
/// Staging directory for atomic writes.
const TMP: &str = "tmp";
/// First manifest line, versioned so the format can evolve.
const HEADER: &str = "# argus-cas v1";

/// A crash-safe, disk-backed store keyed by content hash.
pub struct DiskStore {
    root: PathBuf,
    /// `hash -> byte length`, the in-memory mirror of the manifest.
    index: BTreeMap<Hash, u64>,
    /// Monotonic counter giving each temp file a unique name.
    tmp_seq: u64,
}

impl DiskStore {
    /// Open (or create) a store rooted at `root`, loading its manifest — or
    /// rebuilding the index from the blob tree if the manifest is missing or
    /// unreadable.
    ///
    /// # Errors
    /// [`ArgusError::Io`] if the directory tree cannot be created or read.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join(BLOBS))?;
        fs::create_dir_all(root.join(TMP))?;
        let mut store = Self {
            root,
            index: BTreeMap::new(),
            tmp_seq: 0,
        };
        if store.load_manifest().is_err() {
            store.rebuild()?;
        }
        Ok(store)
    }

    /// Store `bytes`, returning the hash that now names them.
    ///
    /// Storing the same bytes twice is a no-op (deduplication falls out of
    /// content addressing for free).
    ///
    /// # Errors
    /// [`ArgusError::Io`] if the blob or manifest cannot be written.
    pub fn put(&mut self, bytes: &[u8]) -> Result<Hash> {
        let hash = Hash::of(bytes);
        if self.index.contains_key(&hash) {
            return Ok(hash);
        }
        let path = self.blob_path(&hash);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        self.atomic_write(&path, bytes)?;
        self.index.insert(hash, bytes.len() as u64);
        self.write_manifest()?;
        Ok(hash)
    }

    /// Retrieve bytes by hash, **verifying** the hash on the way out.
    ///
    /// # Errors
    /// [`ArgusError::HashMismatch`] if the on-disk blob no longer hashes to its
    /// name (corruption); [`ArgusError::Io`] if an indexed blob is unreadable.
    pub fn get(&self, hash: &Hash) -> Result<Option<Vec<u8>>> {
        if !self.index.contains_key(hash) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        File::open(self.blob_path(hash))?.read_to_end(&mut bytes)?;
        let actual = Hash::of(&bytes);
        if actual != *hash {
            return Err(ArgusError::HashMismatch {
                expected: hash.to_string(),
                actual: actual.to_string(),
            });
        }
        Ok(Some(bytes))
    }

    /// Whether a blob with this hash is held.
    #[must_use]
    pub fn contains(&self, hash: &Hash) -> bool {
        self.index.contains_key(hash)
    }

    /// Number of distinct blobs held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Whether the store is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Total bytes held (per the manifest).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.index.values().sum()
    }

    /// Rebuild the index by scanning the blob tree, then rewrite the manifest.
    ///
    /// This is the recovery path: any blob present on disk is re-adopted, and
    /// the manifest is regenerated from truth.
    ///
    /// # Errors
    /// [`ArgusError::Io`] if the blob tree cannot be read or the manifest
    /// cannot be written.
    pub fn rebuild(&mut self) -> Result<()> {
        let mut index = BTreeMap::new();
        for shard in fs::read_dir(self.root.join(BLOBS))? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(shard.path())? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let Ok(hash) = Hash::from_hex(name) else {
                    continue;
                };
                index.insert(hash, entry.metadata()?.len());
            }
        }
        self.index = index;
        self.write_manifest()
    }

    /// Path of the blob for `hash`, under its two-character shard directory.
    fn blob_path(&self, hash: &Hash) -> PathBuf {
        let hex = hash.to_string();
        self.root.join(BLOBS).join(&hex[..2]).join(&hex)
    }

    /// The manifest path at the store root.
    fn manifest_path(&self) -> PathBuf {
        self.root.join(MANIFEST)
    }

    /// Read the manifest into [`Self::index`].
    ///
    /// # Errors
    /// [`ArgusError::Io`] if the file cannot be read, or
    /// [`ArgusError::Codec`] if a line is malformed. Callers treat any error as
    /// "rebuild instead".
    fn load_manifest(&mut self) -> Result<()> {
        let text = fs::read_to_string(self.manifest_path())?;
        let mut index = BTreeMap::new();
        for (n, line) in text.lines().enumerate() {
            if n == 0 {
                if line.trim() != HEADER {
                    return Err(ArgusError::Codec("bad cas manifest header".into()));
                }
                continue;
            }
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (hex, size) = line
                .split_once(' ')
                .ok_or_else(|| ArgusError::Codec("bad cas manifest line".into()))?;
            let hash = Hash::from_hex(hex)
                .map_err(|e| ArgusError::Codec(format!("bad manifest hash: {e}")))?;
            let size = size
                .parse::<u64>()
                .map_err(|e| ArgusError::Codec(format!("bad manifest size: {e}")))?;
            index.insert(hash, size);
        }
        self.index = index;
        Ok(())
    }

    /// Write the whole index as the manifest, atomically.
    fn write_manifest(&mut self) -> Result<()> {
        let mut text = String::from(HEADER);
        text.push('\n');
        for (hash, size) in &self.index {
            text.push_str(&hash.to_string());
            text.push(' ');
            text.push_str(&size.to_string());
            text.push('\n');
        }
        let path = self.manifest_path();
        self.atomic_write(&path, text.as_bytes())
    }

    /// Write `bytes` to `dest` crash-safely: to a temp file, flushed, then
    /// `rename`d into place.
    fn atomic_write(&mut self, dest: &Path, bytes: &[u8]) -> Result<()> {
        self.tmp_seq += 1;
        let tmp = self
            .root
            .join(TMP)
            .join(format!("{}.{}", std::process::id(), self.tmp_seq));
        {
            let mut file = File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        fs::rename(&tmp, dest)?;
        // Best-effort directory sync so the rename itself is durable. Not every
        // platform permits fsync on a directory, so failures are ignored.
        if let Some(dir) = dest.parent()
            && let Ok(handle) = File::open(dir)
        {
            let _ = handle.sync_all();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::{SystemTime, UNIX_EPOCH};

    /// A unique, currently-empty temp directory for one test.
    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let mut path = std::env::temp_dir();
        path.push(format!("argus-cas-{}-{nanos}-{tag}", std::process::id()));
        path
    }

    #[test]
    fn round_trips_and_dedups_on_disk() {
        let root = temp_root("roundtrip");
        let mut store = DiskStore::open(&root).unwrap();
        let h1 = store.put(b"hello world").unwrap();
        let h2 = store.put(b"hello world").unwrap();
        assert_eq!(h1, h2, "identical bytes must dedup");
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.get(&h1).unwrap().as_deref(),
            Some(b"hello world".as_slice())
        );
        assert!(!store.contains(&Hash::of(b"absent")));
        assert_eq!(store.get(&Hash::of(b"absent")).unwrap(), None);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn survives_a_reopen() {
        let root = temp_root("reopen");
        let hash = {
            let mut store = DiskStore::open(&root).unwrap();
            store.put(b"durable payload").unwrap()
        };
        // Reopen from disk — the manifest should restore the index.
        let store = DiskStore::open(&root).unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.get(&hash).unwrap().as_deref(),
            Some(b"durable payload".as_slice())
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn detects_on_disk_corruption() {
        let root = temp_root("corrupt");
        let mut store = DiskStore::open(&root).unwrap();
        let hash = store.put(b"genuine payload").unwrap();
        // Tamper with the stored file behind the store's back.
        fs::write(store.blob_path(&hash), b"corrupted bytes!").unwrap();
        assert!(matches!(
            store.get(&hash),
            Err(ArgusError::HashMismatch { .. })
        ));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rebuilds_from_blob_tree_when_manifest_is_lost() {
        let root = temp_root("rebuild");
        let (h1, h2) = {
            let mut store = DiskStore::open(&root).unwrap();
            let h1 = store.put(b"first blob").unwrap();
            let h2 = store.put(b"second blob").unwrap();
            (h1, h2)
        };
        // Destroy the manifest; the blob tree still holds the truth.
        fs::remove_file(root.join(MANIFEST)).unwrap();
        let store = DiskStore::open(&root).unwrap();
        assert_eq!(store.len(), 2, "index must be rebuilt by scanning");
        assert_eq!(
            store.get(&h1).unwrap().as_deref(),
            Some(b"first blob".as_slice())
        );
        assert_eq!(
            store.get(&h2).unwrap().as_deref(),
            Some(b"second blob".as_slice())
        );
        // The manifest is regenerated.
        assert!(root.join(MANIFEST).exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tracks_byte_and_entry_counts() {
        let root = temp_root("counts");
        let mut store = DiskStore::open(&root).unwrap();
        assert!(store.is_empty());
        store.put(b"12345").unwrap();
        store.put(b"67890").unwrap();
        store.put(b"12345").unwrap(); // dedup
        assert_eq!(store.len(), 2);
        assert_eq!(store.bytes(), 10);
        fs::remove_dir_all(&root).ok();
    }
}
