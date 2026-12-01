//! OS abstraction. This is the ONLY crate with `#[cfg(target_os)]`.
//! `Platform` is a concrete struct chosen at compile time; it is never used as `dyn`.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod macos;

/// What cloning a volume supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloneCaps {
    pub file_clone: bool,
    pub tree_clone: bool,
}

/// Opaque id of the volume a path lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VolumeId(pub u64);

/// Copy-on-write primitives.
pub trait CloneFs: Send + Sync {
    fn clone_file(&self, src: &Path, dst: &Path) -> io::Result<()>;
    /// Clone a whole directory tree in one call. `Ok(false)` = unsupported natively.
    fn clone_tree(&self, src: &Path, dst: &Path) -> io::Result<bool>;
}

pub trait DiskInfo: Send + Sync {
    fn volume_id(&self, p: &Path) -> io::Result<VolumeId>;
    fn free_bytes(&self, p: &Path) -> io::Result<u64>;
    fn fs_kind(&self, p: &Path) -> io::Result<String>;
}

pub struct Platform;

impl Platform {
    pub fn current() -> &'static Platform {
        static P: Platform = Platform;
        &P
    }

    /// Probe clone support by cloning a small file inside `dir`.
    pub fn probe(&self, dir: &Path) -> CloneCaps {
        let _ = std::fs::create_dir_all(dir);
        let src = dir.join(format!(".tine-probe-{}", std::process::id()));
        let dst = dir.join(format!(".tine-probe-{}.clone", std::process::id()));
        let _ = std::fs::remove_file(&dst);
        let ok = std::fs::write(&src, b"probe").is_ok() && self.clone_file(&src, &dst).is_ok();
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
        CloneCaps {
            file_clone: ok,
            tree_clone: ok && cfg!(target_os = "macos"),
        }
    }

    pub fn pid_alive(&self, pid: u32) -> bool {
        #[cfg(unix)]
        {
            // SAFETY: kill with signal 0 only checks for existence/permission.
            let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
            r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            true
        }
    }
}

impl CloneFs for Platform {
    fn clone_file(&self, src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            macos::clonefile(src, dst)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (src, dst);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "file clone not implemented on this OS yet",
            ))
        }
    }
    fn clone_tree(&self, src: &Path, dst: &Path) -> io::Result<bool> {
        #[cfg(target_os = "macos")]
        {
            macos::clonefile(src, dst).map(|_| true)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (src, dst);
            Ok(false)
        }
    }
}

impl DiskInfo for Platform {
    fn volume_id(&self, p: &Path) -> io::Result<VolumeId> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(VolumeId(std::fs::metadata(p)?.dev()))
        }
        #[cfg(not(unix))]
        {
            let _ = p;
            Ok(VolumeId(0))
        }
    }
    fn free_bytes(&self, p: &Path) -> io::Result<u64> {
        fs4::available_space(p)
    }
    fn fs_kind(&self, p: &Path) -> io::Result<String> {
        #[cfg(target_os = "macos")]
        {
            macos::fs_kind(p)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = p;
            Ok("unknown".into())
        }
    }
}

// ---------- locks ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    Shared,
    Exclusive,
}

/// An advisory file lock, released on drop or when the process dies.
#[derive(Debug)]
pub struct LockGuard {
    _file: File,
    path: std::path::PathBuf,
}

impl LockGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn open_lock(p: &Path) -> io::Result<File> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(p)
}

/// Try to take a lock without blocking. `Ok(None)` = held by someone else.
pub fn try_lock(p: &Path, mode: LockMode) -> io::Result<Option<LockGuard>> {
    use fs4::fs_std::FileExt;
    let f = open_lock(p)?;
    let r = match mode {
        LockMode::Shared => FileExt::try_lock_shared(&f),
        LockMode::Exclusive => FileExt::try_lock_exclusive(&f),
    };
    match r {
        Ok(()) => Ok(Some(LockGuard {
            _file: f,
            path: p.to_path_buf(),
        })),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

/// Take a lock, polling until `timeout`.
pub fn lock(p: &Path, mode: LockMode, timeout: Duration) -> io::Result<LockGuard> {
    let start = Instant::now();
    loop {
        if let Some(g) = try_lock(p, mode)? {
            return Ok(g);
        }
        if start.elapsed() >= timeout {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for lock {}", p.display()),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_excludes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.lock");
        let g = try_lock(&p, LockMode::Exclusive).unwrap().unwrap();
        // fs4 locks are per open file description, so a second open conflicts even in-process.
        assert!(try_lock(&p, LockMode::Exclusive).unwrap().is_none());
        assert!(try_lock(&p, LockMode::Shared).unwrap().is_none());
        drop(g);
        let a = try_lock(&p, LockMode::Shared).unwrap().unwrap();
        let b = try_lock(&p, LockMode::Shared).unwrap();
        assert!(b.is_some());
        drop(a);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn clone_tree_on_apfs() {
        let d = tempfile::tempdir().unwrap();
        let p = Platform::current();
        if !p.probe(d.path()).tree_clone {
            return;
        }
        let src = d.path().join("src");
        std::fs::create_dir_all(src.join("a/b")).unwrap();
        std::fs::write(src.join("a/b/f.txt"), "hello").unwrap();
        let dst = d.path().join("dst");
        assert!(p.clone_tree(&src, &dst).unwrap());
        std::fs::write(dst.join("a/b/f.txt"), "changed").unwrap();
        assert_eq!(
            std::fs::read_to_string(src.join("a/b/f.txt")).unwrap(),
            "hello"
        );
        assert_eq!(p.fs_kind(d.path()).unwrap(), "apfs");
    }
}
