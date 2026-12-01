//! Files drivers: how a base is materialized into a fork folder.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use tine_platform::{CloneFs, DiskInfo, Platform};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DriverKind {
    Apfs,
    Reflink,
    BlockClone,
    Overlay,
    Copy,
}

impl DriverKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DriverKind::Apfs => "apfs",
            DriverKind::Reflink => "reflink",
            DriverKind::BlockClone => "blockclone",
            DriverKind::Overlay => "overlay",
            DriverKind::Copy => "copy",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Apfs,
            Self::Reflink,
            Self::BlockClone,
            Self::Overlay,
            Self::Copy,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
    /// Whether forks cost (almost) no extra disk.
    pub fn is_cow(self) -> bool {
        !matches!(self, DriverKind::Copy)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FilesError {
    #[error("{src} and {dst} are on different volumes; copy-on-write clones need one volume (pass --allow-copy to copy instead)")]
    CrossDevice { src: PathBuf, dst: PathBuf },
    #[error(
        "copy-on-write clones are not supported on this volume (pass --allow-copy to copy instead)"
    )]
    CloneUnsupported,
    #[error("destination already exists: {0}")]
    DestExists(PathBuf),
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> FilesError + '_ {
    move |source| FilesError::Io {
        path: path.to_path_buf(),
        source,
    }
}

pub trait Driver: Send + Sync {
    fn kind(&self) -> DriverKind;
    /// Create `dst` (which must not exist) as a copy of `src`.
    fn materialize(&self, src: &Path, dst: &Path) -> Result<(), FilesError>;
}

/// APFS: one clonefile(2) call clones the whole tree.
pub struct ApfsDriver;

impl Driver for ApfsDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Apfs
    }
    fn materialize(&self, src: &Path, dst: &Path) -> Result<(), FilesError> {
        if dst.exists() {
            return Err(FilesError::DestExists(dst.into()));
        }
        match Platform::current().clone_tree(src, dst) {
            Ok(true) => Ok(()),
            Ok(false) => Err(FilesError::CloneUnsupported),
            Err(e) if e.raw_os_error() == Some(18 /* EXDEV */) => Err(FilesError::CrossDevice {
                src: src.into(),
                dst: dst.into(),
            }),
            Err(e) if e.raw_os_error() == Some(45 /* ENOTSUP */) => {
                Err(FilesError::CloneUnsupported)
            }
            Err(e) => Err(FilesError::Io {
                path: dst.into(),
                source: e,
            }),
        }
    }
}

/// Like `driver.materialize`, but never copies the `exclude` paths (relative, `/`-separated).
/// Only the directories leading to an excluded path are walked; every other entry is
/// materialized whole, so on APFS this stays a handful of clonefile calls.
pub fn materialize_excluding(
    driver: &dyn Driver,
    src: &Path,
    dst: &Path,
    exclude: &[&str],
) -> Result<(), FilesError> {
    if exclude.is_empty() {
        return driver.materialize(src, dst);
    }
    if dst.exists() {
        return Err(FilesError::DestExists(dst.into()));
    }
    std::fs::create_dir(dst).map_err(io_at(dst))?;
    let perm = std::fs::metadata(src).map_err(io_at(src))?.permissions();
    for entry in std::fs::read_dir(src).map_err(io_at(src))? {
        let entry = entry.map_err(io_at(src))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let mut inner = Vec::new();
        let mut skip = false;
        for e in exclude {
            match e.split_once('/') {
                None if *e == name => skip = true,
                Some((head, rest)) if head == name && !rest.is_empty() => inner.push(rest),
                _ => {}
            }
        }
        let (from, to) = (entry.path(), dst.join(&*name));
        let is_dir = entry.file_type().map_err(io_at(&from))?.is_dir();
        if skip {
            continue;
        } else if !inner.is_empty() && is_dir {
            materialize_excluding(driver, &from, &to, &inner)?;
        } else {
            driver.materialize(&from, &to)?;
        }
    }
    std::fs::set_permissions(dst, perm).map_err(io_at(dst))?;
    Ok(())
}

/// Portable fallback: walk and copy (symlinks preserved, permissions kept by fs::copy).
pub struct CopyDriver;

impl Driver for CopyDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Copy
    }
    fn materialize(&self, src: &Path, dst: &Path) -> Result<(), FilesError> {
        if dst.exists() {
            return Err(FilesError::DestExists(dst.into()));
        }
        copy_tree(src, dst)
    }
}

pub fn copy_tree(src: &Path, dst: &Path) -> Result<(), FilesError> {
    for entry in walkdir::WalkDir::new(src).follow_links(false) {
        let entry = entry.map_err(|e| FilesError::Io {
            path: src.into(),
            source: e.into(),
        })?;
        let rel = entry
            .path()
            .strip_prefix(src)
            .expect("walk stays under src");
        let target = dst.join(rel);
        let ft = entry.file_type();
        if ft.is_dir() {
            std::fs::create_dir_all(&target).map_err(io_at(&target))?;
            let perm = entry
                .metadata()
                .map_err(|e| FilesError::Io {
                    path: target.clone(),
                    source: e.into(),
                })?
                .permissions();
            std::fs::set_permissions(&target, perm).map_err(io_at(&target))?;
        } else if ft.is_symlink() {
            let link = std::fs::read_link(entry.path()).map_err(io_at(entry.path()))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link, &target).map_err(io_at(&target))?;
            #[cfg(not(unix))]
            let _ = link;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), &target).map_err(io_at(&target))?;
        }
        // sockets/fifos are skipped on purpose.
    }
    Ok(())
}

/// Pick the best driver for a store directory. Copy is returned only when `allow_copy`.
pub fn select_driver(store: &Path, allow_copy: bool) -> Result<Box<dyn Driver>, FilesError> {
    let caps = Platform::current().probe(store);
    if caps.tree_clone {
        return Ok(Box::new(ApfsDriver));
    }
    if allow_copy {
        return Ok(Box::new(CopyDriver));
    }
    Err(FilesError::CloneUnsupported)
}

pub fn driver_for(kind: DriverKind) -> Box<dyn Driver> {
    match kind {
        DriverKind::Apfs => Box::new(ApfsDriver),
        _ => Box::new(CopyDriver),
    }
}

/// True when both paths are on the same volume.
pub fn same_volume(a: &Path, b: &Path) -> io::Result<bool> {
    let p = Platform::current();
    Ok(p.volume_id(a)? == p.volume_id(b)?)
}

/// Total size in bytes of regular files under `p` (used for the copy free-space check).
pub fn tree_size(p: &Path) -> u64 {
    walkdir::WalkDir::new(p)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path) {
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("a/b/f.txt"), "hello").unwrap();
        std::fs::write(root.join("zero"), "").unwrap();
        std::fs::write(root.join("üñí.txt"), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(root.join("run.sh"), "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            std::os::unix::fs::symlink("a/b/f.txt", root.join("rel-link")).unwrap();
            std::os::unix::fs::symlink("/nonexistent/x", root.join("dangling")).unwrap();
        }
    }

    fn check(driver: &dyn Driver) {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        fixture(&src);
        let dst = d.path().join("dst");
        driver.materialize(&src, &dst).unwrap();
        assert_eq!(
            std::fs::read_to_string(dst.join("a/b/f.txt")).unwrap(),
            "hello"
        );
        assert!(dst.join("empty").is_dir());
        assert_eq!(std::fs::read(dst.join("zero")).unwrap().len(), 0);
        assert!(dst.join("üñí.txt").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dst.join("run.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
            assert_eq!(
                std::fs::read_link(dst.join("rel-link")).unwrap(),
                Path::new("a/b/f.txt")
            );
            assert_eq!(
                std::fs::read_link(dst.join("dangling")).unwrap(),
                Path::new("/nonexistent/x")
            );
        }
        // isolation
        std::fs::write(dst.join("a/b/f.txt"), "changed").unwrap();
        assert_eq!(
            std::fs::read_to_string(src.join("a/b/f.txt")).unwrap(),
            "hello"
        );
        // dst must not exist
        assert!(matches!(
            driver.materialize(&src, &dst),
            Err(FilesError::DestExists(_))
        ));
    }

    #[test]
    fn copy_driver() {
        check(&CopyDriver);
    }

    #[test]
    fn apfs_driver_if_available() {
        let d = tempfile::tempdir().unwrap();
        if Platform::current().probe(d.path()).tree_clone {
            check(&ApfsDriver);
        }
    }
}
