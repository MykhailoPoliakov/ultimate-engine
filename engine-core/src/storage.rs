//! Project storage. A project is a tree of files that lives either in a normal
//! directory or packed into one `.ult` file; both are read into the same [`Files`]
//! map, so everything above this module is independent of the format.
//!
//! `.ult` layout (all integers little endian):
//!
//! ```text
//! "ULT\x1A"  u32 version  u32 entry count
//! entry:  u16 path length, path (UTF-8), u8 method (0 stored, 1 zlib),
//!         u64 size, u64 stored size, u32 CRC-32 of the content, content
//! ```
//!
//! Paths use `/`; a path ending in `/` is an empty directory.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::{fmt, fs, io};

pub const MAGIC: &[u8; 4] = b"ULT\x1A";
pub const CONTAINER_VERSION: u32 = 1;
pub const EXTENSION: &str = "ult";
/// Largest single file accepted from an archive.
const MAX_ENTRY: u64 = 1 << 30;
/// Folders that are rebuildable and never part of the project.
const SKIPPED: [&str; 4] = ["Cache", "Build", ".git", "target"];

/// Relative path (with `/` separators) to content.
pub type Files = BTreeMap<String, Vec<u8>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Folder,
    Binary,
}

impl Format {
    /// Existing files are archives; new paths are archives when named `*.ult`.
    pub fn of(path: &Path) -> Self {
        let named = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION));
        if path.is_file() || (named && !path.is_dir()) {
            Self::Binary
        } else {
            Self::Folder
        }
    }
}

#[derive(Debug)]
pub enum StorageError {
    Io(PathBuf, io::Error),
    Corrupt(String),
    UnsafePath(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(path, e) => write!(f, "{}: {e}", path.display()),
            Self::Corrupt(why) => write!(f, "corrupt project file: {why}"),
            Self::UnsafePath(p) => write!(f, "unsafe path: {p}"),
        }
    }
}

impl std::error::Error for StorageError {}

/// Rejects anything that could escape the project: absolute paths, `..`,
/// drive letters and backslashes.
pub fn check_path(path: &str) -> Result<(), StorageError> {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let safe = !trimmed.is_empty()
        && !trimmed.contains(['\\', ':', '\0'])
        && !trimmed
            .split('/')
            .any(|part| part.is_empty() || part == ".")
        && Path::new(trimmed)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    safe.then_some(())
        .ok_or_else(|| StorageError::UnsafePath(path.to_owned()))
}

fn crc32(bytes: &[u8]) -> u32 {
    let table: [u32; 256] = std::array::from_fn(|i| {
        (0..8).fold(i as u32, |c, _| {
            if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            }
        })
    });
    !bytes.iter().fold(!0u32, |c, &b| {
        table[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8)
    })
}

/// Packs files into the binary container.
pub fn encode(files: &Files) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&CONTAINER_VERSION.to_le_bytes());
    let count =
        u32::try_from(files.len()).map_err(|_| StorageError::Corrupt("too many files".into()))?;
    out.extend_from_slice(&count.to_le_bytes());
    for (path, content) in files {
        check_path(path)?;
        let length =
            u16::try_from(path.len()).map_err(|_| StorageError::UnsafePath(path.clone()))?;
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(content, 6);
        let (method, stored) = if packed.len() < content.len() {
            (1u8, packed.as_slice())
        } else {
            (0u8, content.as_slice())
        };
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.push(method);
        out.extend_from_slice(&(content.len() as u64).to_le_bytes());
        out.extend_from_slice(&(stored.len() as u64).to_le_bytes());
        out.extend_from_slice(&crc32(content).to_le_bytes());
        out.extend_from_slice(stored);
    }
    Ok(out)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], StorageError> {
        if n > self.0.len() {
            return Err(StorageError::Corrupt("file is truncated".into()));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], StorageError> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }
}

/// Unpacks a binary container, verifying every checksum and path.
pub fn decode(bytes: &[u8]) -> Result<Files, StorageError> {
    let corrupt = |why: &str| StorageError::Corrupt(why.to_owned());
    let mut r = Reader(bytes);
    if r.take(4).ok() != Some(MAGIC.as_slice()) {
        return Err(corrupt("not a .ult project"));
    }
    let version = u32::from_le_bytes(r.array()?);
    if version != CONTAINER_VERSION {
        return Err(corrupt(&format!("unsupported version {version}")));
    }
    let count = u32::from_le_bytes(r.array()?);
    let mut files = Files::new();
    for _ in 0..count {
        let length = u16::from_le_bytes(r.array()?);
        let path = std::str::from_utf8(r.take(usize::from(length))?)
            .map_err(|_| corrupt("path is not UTF-8"))?
            .to_owned();
        check_path(&path)?;
        let [method] = r.array()?;
        let size = u64::from_le_bytes(r.array()?);
        let stored = u64::from_le_bytes(r.array()?);
        let checksum = u32::from_le_bytes(r.array()?);
        if size > MAX_ENTRY {
            return Err(corrupt("entry is too large"));
        }
        let data = r.take(usize::try_from(stored).map_err(|_| corrupt("entry is too large"))?)?;
        let content = match method {
            0 => data.to_vec(),
            // The limit stops a tiny archive from expanding without bound.
            1 => miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, size as usize)
                .map_err(|_| corrupt(&format!("cannot decompress {path}")))?,
            _ => return Err(corrupt("unknown compression")),
        };
        if content.len() as u64 != size || crc32(&content) != checksum {
            return Err(corrupt(&format!("checksum mismatch in {path}")));
        }
        if files.insert(path, content).is_some() {
            return Err(corrupt("duplicate path"));
        }
    }
    Ok(files)
}

fn walk(root: &Path, prefix: &str, files: &mut Files) -> Result<(), StorageError> {
    let dir = root.join(prefix);
    let fail = |e| StorageError::Io(dir.clone(), e);
    let mut empty = true;
    for entry in fs::read_dir(&dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        empty = false;
        let path = format!("{prefix}{name}");
        let kind = entry.file_type().map_err(fail)?;
        // Symlinks could point outside the project.
        if kind.is_symlink() || name.contains(".tmp-") {
            continue;
        }
        if kind.is_dir() {
            if !(prefix.is_empty() && SKIPPED.contains(&name.as_str())) {
                walk(root, &format!("{path}/"), files)?;
            }
        } else {
            let content = fs::read(entry.path()).map_err(|e| StorageError::Io(entry.path(), e))?;
            files.insert(path, content);
        }
    }
    if empty && !prefix.is_empty() {
        files.insert(prefix.to_owned(), Vec::new());
    }
    Ok(())
}

/// Reads a whole project in either format. A missing path reads as empty.
///
/// For folders, `only` limits reading to these files or directories (ending in
/// `/`); archives are always read completely.
pub fn read(root: &Path, only: Option<&[&str]>) -> Result<Files, StorageError> {
    let fail = |e| StorageError::Io(root.to_owned(), e);
    if !root.exists() {
        return Ok(Files::new());
    }
    if Format::of(root) == Format::Binary {
        return decode(&fs::read(root).map_err(fail)?);
    }
    let mut files = Files::new();
    let Some(only) = only else {
        walk(root, "", &mut files)?;
        return Ok(files);
    };
    for part in only {
        let full = root.join(part);
        if part.ends_with('/') {
            if full.is_dir() {
                walk(root, part, &mut files)?;
            }
        } else if full.is_file() {
            let content = fs::read(&full).map_err(|e| StorageError::Io(full.clone(), e))?;
            files.insert((*part).to_owned(), content);
        }
    }
    Ok(files)
}

/// Replaces a file without ever leaving a half written one behind.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let fail = |e| StorageError::Io(path.to_owned(), e);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(fail)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".tmp-{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, bytes).map_err(fail)?;
    fs::rename(&temporary, path).map_err(|e| {
        let _ = fs::remove_file(&temporary);
        fail(e)
    })
}

/// Makes the stored project go from `old` (what is there now) to `new`.
pub fn write(root: &Path, old: &Files, new: &Files) -> Result<(), StorageError> {
    if Format::of(root) == Format::Binary {
        if old != new || !root.is_file() {
            write_atomic(root, &encode(new)?)?;
        }
        return Ok(());
    }
    let manifest = crate::project::MANIFEST;
    fs::create_dir_all(root).map_err(|e| StorageError::Io(root.to_owned(), e))?;
    let obsolete: Vec<&String> = old.keys().filter(|p| !new.contains_key(*p)).collect();
    // Only a file standing where a directory must go (or the reverse) is
    // removed up front; the rest goes after the new manifest is in place.
    let blocks = |path: &str| {
        let bare = path.trim_end_matches('/');
        new.keys()
            .any(|n| n.trim_end_matches('/') == bare || n.starts_with(&format!("{bare}/")))
    };
    for path in obsolete.iter().filter(|p| blocks(p)) {
        remove(root, path)?;
    }
    // The manifest goes last so it never refers to files not yet written.
    let ordered = new
        .iter()
        .filter(|(p, _)| *p != manifest)
        .chain(new.get_key_value(manifest));
    for (path, content) in ordered {
        check_path(path)?;
        let full = root.join(path);
        if path.ends_with('/') {
            fs::create_dir_all(&full).map_err(|e| StorageError::Io(full.clone(), e))?;
        } else if old.get(path) != Some(content) {
            write_atomic(&full, content)?;
        }
    }
    for path in obsolete.iter().filter(|p| !blocks(p)) {
        remove(root, path)?;
    }
    Ok(())
}

fn remove(root: &Path, path: &str) -> Result<(), StorageError> {
    check_path(path)?;
    let full = root.join(path);
    let directory = path.ends_with('/');
    let removed = if directory {
        fs::remove_dir(&full)
    } else {
        fs::remove_file(&full)
    };
    match removed {
        // A directory that gained files is simply kept.
        Err(e) if e.kind() != io::ErrorKind::NotFound && !directory => {
            Err(StorageError::Io(full, e))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Files {
        Files::from([
            ("project.engine".to_owned(), b"{}".to_vec()),
            ("Scenes/main.scene".to_owned(), b"scene ".repeat(100)),
            ("Assets/Textures/noise.bin".to_owned(), (0..=255).collect()),
            ("Source/empty/".to_owned(), Vec::new()),
        ])
    }

    #[test]
    fn archive_round_trip_is_lossless_and_compresses() {
        let files = sample();
        let bytes = encode(&files).unwrap();
        assert!(bytes.len() < 700, "{}", bytes.len());
        assert_eq!(decode(&bytes).unwrap(), files);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn damaged_archives_are_rejected() {
        let good = encode(&sample()).unwrap();
        assert!(decode(b"BLENDER").is_err());
        assert!(decode(&good[..good.len() - 1]).is_err());
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;
        assert!(decode(&flipped).is_err());
    }

    #[test]
    fn paths_that_escape_are_rejected() {
        for bad in ["", "..", "a/../b", "/etc", "C:/x", "a\\b", "a//b", "./a"] {
            assert!(check_path(bad).is_err(), "{bad}");
        }
        for good in ["a", "a/b.c", "Source/lib/"] {
            assert!(check_path(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn both_formats_read_back_what_was_written() {
        let base = std::env::temp_dir().join(format!("ue-storage-{}", uuid::Uuid::new_v4()));
        let files = sample();
        for root in [base.join("folder"), base.join("packed.ult")] {
            write(&root, &Files::new(), &files).unwrap();
            assert_eq!(read(&root, None).unwrap(), files, "{}", root.display());
            let mut fewer = files.clone();
            fewer.remove("Scenes/main.scene");
            write(&root, &files, &fewer).unwrap();
            assert!(!read(&root, None).unwrap().contains_key("Scenes/main.scene"));
        }
        fs::remove_dir_all(base).unwrap();
    }
}
