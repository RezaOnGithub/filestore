//! Artifacts: extractor outputs too large for a JSON payload, such as
//! thumbnails (DESIGN.md §4.2). Each is a file in the catalog directory,
//!
//! ```text
//! <catalog>/artifacts/<blob public id>/<extractor>-<16 hex digits>.<ext>
//! ```
//!
//! where the hex digits hash the extractor's version and configuration, so
//! one Blob has one file per extractor identity. Nothing in the name derives
//! from the content. The `derived_metadata` payload refers to the file by
//! its path relative to the catalog directory (`artifact`) and records its
//! `media_type`, `size`, and `blake3`; a file that no row refers to is
//! garbage, which `sweep` removes when the catalog is opened.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};

use crate::{Error, Result};

/// The directory under the catalog that holds artifacts.
pub const DIR: &str = "artifacts";

/// The file name of an extractor identity's artifact.
pub fn file_name(extractor: &str, version: &str, config: &str, extension: &str) -> String {
    let mut h = blake3::Hasher::new();
    h.update(version.as_bytes());
    h.update(b"\0");
    h.update(config.as_bytes());
    format!("{extractor}-{}.{extension}", &h.finalize().to_hex()[..16])
}

/// The path of an artifact relative to the catalog directory, as payloads
/// record it.
pub fn relative_path(blob: &str, file_name: &str) -> String {
    format!("{DIR}/{blob}/{file_name}")
}

/// The file an artifact path names, if it has the shape this module gives
/// artifact paths. Payloads come from the catalog, but nothing outside
/// `artifacts/` is ever read on their word.
fn resolve(catalog: &Path, rel: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = rel.split('/').collect();
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains('\0');
    match parts.as_slice() {
        [DIR, blob, name] if plain(blob) && plain(name) => Some(catalog.join(rel)),
        _ => None,
    }
}

/// Write an artifact atomically and durably: to a temporary file in the
/// same directory, synced, renamed into place, and the directory synced,
/// with its parents if they were just created. The caller commits the row
/// that refers to the file afterwards, and SQLite syncs that commit, so
/// after a power loss the row cannot have survived without its file. A
/// rename replaces an orphan of the same name left by an earlier failure.
pub fn write(catalog: &Path, rel: &str, bytes: &[u8]) -> io::Result<()> {
    let path = resolve(catalog, rel)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("not an artifact path: {rel}")))?;
    let dir = path.parent().expect("an artifact path has a directory");
    let top = catalog.join(DIR);
    let (new_top, new_dir) = (!top.exists(), !dir.exists());
    fs::create_dir_all(dir)?;
    let name = path.file_name().expect("an artifact path has a file name").to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut f = File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, &path)?;
    sync_dir(dir)?;
    if new_dir {
        sync_dir(&top)?;
    }
    if new_top {
        sync_dir(catalog)?;
    }
    Ok(())
}

/// Make a directory's entries durable.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Whether the file an artifact path names is there.
pub fn exists(catalog: &Path, rel: &str) -> bool {
    resolve(catalog, rel).is_some_and(|p| p.is_file())
}

/// An artifact's bytes and media type.
pub struct Artifact {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// Read the artifact `name` of Blob `blob` (a public ID). Only a file that a
/// `derived_metadata` row of that Blob refers to is read.
pub fn read(conn: &Connection, catalog: &Path, blob: &str, name: &str) -> Result<Artifact> {
    let blob_id: i64 = conn
        .query_row("SELECT id FROM blobs WHERE public_id = ?1", [blob], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::NotFound(blob.to_string()))?;
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT json_extract(payload, '$.artifact'), json_extract(payload, '$.media_type')
             FROM derived_metadata WHERE blob_id = ?1 AND json_extract(payload, '$.artifact') = ?2",
            rusqlite::params![blob_id, relative_path(blob, name)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (rel, media_type) = row.ok_or_else(|| Error::NotFound(format!("{blob} has no artifact {name:?}")))?;
    let path = resolve(catalog, &rel).ok_or_else(|| {
        let e = io::Error::new(io::ErrorKind::InvalidData, "not an artifact path");
        Error::io(format!("reading artifact {rel}"), e)
    })?;
    let bytes = fs::read(&path).map_err(|e| match e.kind() {
        // The result stays; a Verify that names the extractor and reads the
        // content writes the file again.
        io::ErrorKind::NotFound => Error::NotFound(format!(
            "the file of {blob}'s artifact {name:?} is missing from the catalog; a Verify that names its extractor makes it again"
        )),
        _ => Error::io(format!("reading artifact {rel}"), e),
    })?;
    Ok(Artifact { media_type, bytes })
}

/// Remove the files under `artifacts/` that no `derived_metadata` row refers
/// to: those written for results that were then rolled back, by a crash or
/// a failed scan, and leftover temporary files. Directories that this
/// module does not create are left alone. Returns the number of files
/// removed.
pub fn sweep(conn: &Connection, catalog: &Path) -> Result<usize> {
    let top = catalog.join(DIR);
    let io_err = |what: &Path, e| Error::io(format!("sweeping {}", what.display()), e);
    let entries = match fs::read_dir(&top) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io_err(&top, e)),
    };
    let mut referenced = conn.prepare(
        "SELECT json_extract(d.payload, '$.artifact') FROM derived_metadata d JOIN blobs b ON b.id = d.blob_id
         WHERE b.public_id = ?1 AND json_type(d.payload, '$.artifact') = 'text'",
    )?;
    let mut removed = 0;
    for entry in entries {
        let entry = entry.map_err(|e| io_err(&top, e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| io_err(&path, e))?;
        if !kind.is_dir() {
            fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
            removed += 1;
            continue;
        }
        let blob = entry.file_name().to_string_lossy().into_owned();
        let keep: HashSet<String> = referenced
            .query_map([&blob], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut left = 0;
        for file in fs::read_dir(&path).map_err(|e| io_err(&path, e))? {
            let file = file.map_err(|e| io_err(&path, e))?;
            let name = file.file_name().to_string_lossy().into_owned();
            let is_dir = file.file_type().map_err(|e| io_err(&file.path(), e))?.is_dir();
            if is_dir || keep.contains(&relative_path(&blob, &name)) {
                left += 1;
                continue;
            }
            fs::remove_file(file.path()).map_err(|e| io_err(&file.path(), e))?;
            removed += 1;
        }
        if left == 0 {
            fs::remove_dir(&path).map_err(|e| io_err(&path, e))?;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_derive_from_the_identity_only() {
        let a = file_name("thumbnail", "1", "{\"size\":256}", "png");
        assert!(a.starts_with("thumbnail-") && a.ends_with(".png") && a.len() == "thumbnail-.png".len() + 16, "{a}");
        assert_eq!(a, file_name("thumbnail", "1", "{\"size\":256}", "png"));
        assert_ne!(a, file_name("thumbnail", "2", "{\"size\":256}", "png"));
        assert_ne!(a, file_name("thumbnail", "1", "{\"size\":128}", "png"));
        assert_eq!(relative_path("blob_x", &a), format!("artifacts/blob_x/{a}"));
    }

    #[test]
    fn only_artifact_paths_resolve() {
        let c = Path::new("/cat");
        assert_eq!(resolve(c, "artifacts/blob_x/t.png"), Some(PathBuf::from("/cat/artifacts/blob_x/t.png")));
        for bad in ["catalog.sqlite", "artifacts/t.png", "artifacts/../token", "artifacts/blob_x/../../token", "artifacts/blob_x/.t.png.tmp", "/etc/passwd", "artifacts//t.png"] {
            assert_eq!(resolve(c, bad), None, "{bad}");
        }
    }

    #[test]
    fn the_sweep_keeps_referenced_files_only() {
        let tmp = crate::test_tmp();
        let cat = tmp.path();
        // A bare schema without foreign keys: one row of each kind is enough.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        conn.execute_batch(include_str!("schema.sql")).unwrap();
        conn.execute_batch(
            "INSERT INTO scans (id, public_id, operation, targets, requested_at, state)
               VALUES (1, 'scan_a', 'verify', '[]', 0, 'running');
             INSERT INTO blobs (id, public_id, digest, size, admitted_from_read_id, created_at)
               VALUES (1, 'blob_a', zeroblob(32), 1, 1, 0);
             INSERT INTO derived_metadata (blob_id, extractor, version, config, payload, scan_id, read_id, created_at)
               VALUES (1, 'thumbnail', '1', '{}', '{\"artifact\":\"artifacts/blob_a/kept.png\"}', 1, 1, 0);",
        )
        .unwrap();
        for (rel, bytes) in [
            ("artifacts/blob_a/kept.png", "kept"),
            ("artifacts/blob_a/orphan.png", "orphan"),
            ("artifacts/blob_a/.kept.png.tmp", "temporary"),
            ("artifacts/blob_b/orphan.png", "orphan of an unknown Blob"),
            ("artifacts/stray", "not in a Blob's directory"),
            ("artifacts/blob_c/nested/x", "not made here"),
        ] {
            let p = cat.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        assert_eq!(sweep(&conn, cat).unwrap(), 4);
        assert!(cat.join("artifacts/blob_a/kept.png").exists());
        assert!(!cat.join("artifacts/blob_b").exists(), "an emptied directory goes too");
        assert!(cat.join("artifacts/blob_c/nested/x").exists());
        let mut left: Vec<_> = fs::read_dir(cat.join("artifacts")).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, vec!["blob_a", "blob_c"]);
        assert_eq!(sweep(&conn, cat).unwrap(), 0);
        assert_eq!(sweep(&conn, &cat.join("none")).unwrap(), 0, "no artifacts directory");
    }

    #[test]
    fn a_write_leaves_only_the_artifact() {
        let tmp = crate::test_tmp();
        let rel = relative_path("blob_x", "t.png");
        write(tmp.path(), &rel, b"one").unwrap();
        write(tmp.path(), &rel, b"two").unwrap();
        let dir = tmp.path().join("artifacts/blob_x");
        let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec!["t.png"]);
        assert_eq!(fs::read(dir.join("t.png")).unwrap(), b"two");
        assert!(write(tmp.path(), "artifacts/../x", b"").is_err());
    }
}
