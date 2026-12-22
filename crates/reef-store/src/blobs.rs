//! Object storage abstraction (implemented over S3 by `reef-blob`, and in memory for tests).
use crate::StoreError;
use std::sync::Mutex;
use std::collections::BTreeMap;


#[derive(Clone, Debug, PartialEq)]
pub struct BlobInfo {
    pub key: String,
    pub size: u64,
}

pub trait Blobs: Send + Sync {
    /// Store an object. Callers use unique keys (content hash or timestamp) and never overwrite.
    fn put(&self, key: &str, bytes: &[u8], content_type: &str) -> Result<(), StoreError>;
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError>;
    fn list(&self, prefix: &str, limit: usize) -> Result<Vec<BlobInfo>, StoreError>;
    fn describe(&self) -> String;
}

#[derive(Default)]
pub struct MemBlobs {
    m: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemBlobs {
    pub fn new() -> MemBlobs {
        MemBlobs::default()
    }
    /// Test hook: replace an object's bytes behind the application's back (simulates tampering in the bucket).
    pub fn tamper(&self, key: &str, bytes: &[u8]) {
        self.m.lock().unwrap().insert(key.to_string(), bytes.to_vec());
    }
}

impl Blobs for MemBlobs {
    fn put(&self, key: &str, bytes: &[u8], _content_type: &str) -> Result<(), StoreError> {
        self.m.lock().unwrap().insert(key.to_string(), bytes.to_vec());
        Ok(())
    }
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.m.lock().unwrap().get(key).cloned())
    }
    fn list(&self, prefix: &str, limit: usize) -> Result<Vec<BlobInfo>, StoreError> {
        Ok(self.m.lock().unwrap().iter().filter(|(k, _)| k.starts_with(prefix)).take(limit).map(|(k, v)| BlobInfo { key: k.clone(), size: v.len() as u64 }).collect())
    }
    fn describe(&self) -> String {
        "in-memory objects".into()
    }
}

/// Objects as files under a directory: the default for single-node installs without an S3 server. Keys may contain
/// `/` (sub-directories); `..`, absolute paths and empty segments are refused, writes are atomic (temporary file,
/// then rename), and an existing object is never replaced.
pub struct FsBlobs {
    root: std::path::PathBuf,
}

impl FsBlobs {
    pub fn new(root: impl Into<std::path::PathBuf>) -> Result<FsBlobs, StoreError> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|e| StoreError::Io(format!("{}: {e}", root.display())))?;
        Ok(FsBlobs { root })
    }

    fn path(&self, key: &str) -> Result<std::path::PathBuf, StoreError> {
        if key.is_empty() || key.starts_with('/') || key.contains('\\') || key.split('/').any(|p| p.is_empty() || p == "." || p == ".." || p.starts_with(".tmp-")) {
            return Err(StoreError::Conflict(format!("invalid object key '{key}'")));
        }
        Ok(self.root.join(key))
    }

    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<BlobInfo>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                Self::walk(&p, base, out);
            } else if let (Ok(rel), Ok(md)) = (p.strip_prefix(base), e.metadata()) {
                let key = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
                if !key.split('/').any(|s| s.starts_with(".tmp-")) {
                    out.push(BlobInfo { key, size: md.len() });
                }
            }
        }
    }
}

impl Blobs for FsBlobs {
    fn put(&self, key: &str, bytes: &[u8], _content_type: &str) -> Result<(), StoreError> {
        let p = self.path(key)?;
        if p.exists() {
            return match std::fs::read(&p) {
                Ok(old) if old == bytes => Ok(()),
                _ => Err(StoreError::Conflict(format!("object '{key}' already exists"))),
            };
        }
        let dir = p.parent().ok_or_else(|| StoreError::Conflict("invalid object key".into()))?;
        std::fs::create_dir_all(dir).map_err(|e| StoreError::Io(e.to_string()))?;
        let tmp = dir.join(format!(".tmp-{}-{}", std::process::id(), key.len()));
        std::fs::write(&tmp, bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        std::fs::rename(&tmp, &p).map_err(|e| StoreError::Io(e.to_string()))
    }
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match std::fs::read(self.path(key)?) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Io(e.to_string())),
        }
    }
    fn list(&self, prefix: &str, limit: usize) -> Result<Vec<BlobInfo>, StoreError> {
        let mut v = vec![];
        Self::walk(&self.root, &self.root, &mut v);
        v.retain(|b| b.key.starts_with(prefix));
        v.sort_by(|a, b| a.key.cmp(&b.key));
        v.truncate(limit);
        Ok(v)
    }
    fn describe(&self) -> String {
        format!("files under {}", self.root.display())
    }
}

#[cfg(test)]
mod fs_tests {
    use super::*;

    #[test]
    fn fs_blobs_round_trip_refuse_traversal_and_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("reef-fsblobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let b = FsBlobs::new(&dir).unwrap();
        b.put("cases/1/aa/note.txt", b"hello", "text/plain").unwrap();
        assert_eq!(b.get("cases/1/aa/note.txt").unwrap().as_deref(), Some(&b"hello"[..]));
        assert_eq!(b.get("cases/1/missing").unwrap(), None);
        assert!(b.put("cases/1/aa/note.txt", b"hello", "text/plain").is_ok(), "same bytes again is a no-op");
        assert!(b.put("cases/1/aa/note.txt", b"changed", "text/plain").is_err(), "no overwrite");
        for bad in ["../x", "/etc/passwd", "a//b", "a/../b", "", "a\\b", "a/.tmp-1"] {
            assert!(b.put(bad, b"x", "t").is_err() && b.get(bad).is_err(), "{bad}");
        }
        b.put("cases/2/bb/other.txt", b"abc", "text/plain").unwrap();
        let l = b.list("cases/1/", 10).unwrap();
        assert_eq!(l, vec![BlobInfo { key: "cases/1/aa/note.txt".into(), size: 5 }]);
        assert_eq!(b.list("", 1).unwrap().len(), 1, "limit applies");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
