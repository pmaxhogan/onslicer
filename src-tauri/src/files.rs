//! Whole-file writes that a reader never sees half done: the bytes go to a
//! temporary file next to the target, which is then renamed over it. A slicer
//! reloading an export, or a crash in the middle of a write, gets the old
//! file or the new one.

use std::fs::File;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Windows refuses to rename over a file another program has open (a slicer
/// or virus scanner reading it), which usually lasts well under a second.
const RENAME_TRIES: u32 = 15;
const RENAME_PAUSE: Duration = Duration::from_millis(100);

/// Writes `bytes` to `path`, creating its directory.
pub async fn write(path: &Path, bytes: Vec<u8>) -> Result<(), String> {
    let path = path.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        write_sync(&path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
    })
    .await
    .map_err(|e| format!("write task failed: {e}"))?
}

/// Gives a finished folder its real name, which must be free. Windows refuses
/// while a virus scanner still looks at a file in it.
pub async fn rename_dir(from: &Path, to: &Path) -> Result<(), String> {
    let mut tries = 0;
    loop {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(_) if cfg!(windows) && tries < RENAME_TRIES => {
                tries += 1;
                tokio::time::sleep(RENAME_PAUSE).await;
            }
            Err(e) => return Err(format!("cannot make {}: {e}", to.display())),
        }
    }
}

pub fn write_sync(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let (file, tmp) = create_temp(|| temp_path(path))?;
    let done = fill(file, bytes).and_then(|()| replace(&tmp, path, bytes));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// `parent/name`, made if need be. Not a link to somewhere else: a library can
/// be a folder that others write to.
pub fn real_dir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = parent.join(name);
    let failed = |e| format!("cannot make {}: {e}", dir.display());
    match std::fs::create_dir(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(failed(e)),
        _ => {}
    }
    let kind = std::fs::symlink_metadata(&dir).map_err(failed)?;
    if kind.is_dir() {
        Ok(dir)
    } else {
        Err(format!("{} is not a folder of its own", dir.display()))
    }
}

/// The bytes of a file, none if there is nothing. Not of what a link points to,
/// see [`real_dir`].
pub async fn read_real(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let failed = |e| format!("cannot read {}: {e}", path.display());
    match tokio::fs::symlink_metadata(path).await {
        Ok(kind) if kind.is_file() => tokio::fs::read(path).await.map(Some).map_err(failed),
        Ok(_) => Err(format!("{} is not a file of its own", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(e)),
    }
}

/// Whether the bytes of a file are only in a cloud folder (iCloud Drive, OneDrive).
/// Reading any of them downloads all, and waits for that as long as it takes.
/// False when that cannot be told.
pub fn is_only_in_cloud(file: &Path) -> bool {
    // No program can mark a file so by itself.
    #[cfg(test)]
    if file.with_extension("only-in-cloud").exists() {
        return true;
    }
    std::fs::metadata(file).is_ok_and(|meta| has_cloud_mark(&meta))
}

#[cfg(target_os = "macos")]
fn has_cloud_mark(meta: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    // SF_DATALESS in sys/stat.h
    meta.st_flags() & 0x4000_0000 != 0
}

#[cfg(windows)]
fn has_cloud_mark(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_OFFLINE, _RECALL_ON_OPEN and _RECALL_ON_DATA_ACCESS
    meta.file_attributes() & (0x1000 | 0x4_0000 | 0x40_0000) != 0
}

#[cfg(not(any(target_os = "macos", windows)))]
fn has_cloud_mark(_: &std::fs::Metadata) -> bool {
    false
}

/// Creates `dir` if need be, for this user only. On Windows the folder above
/// (`%APPDATA%`) sees to that.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A name in the same directory (so the rename stays on one volume) that
/// nobody can guess and no cache file name starts with.
fn temp_path(path: &Path) -> PathBuf {
    // Each RandomState has other keys.
    let n = RandomState::new().build_hasher().finish();
    path.with_file_name(format!(".onslicer-{n:016x}.tmp"))
}

/// A new file at one of the paths `name` gives. Never one that exists: it
/// could be a link to a file elsewhere, which would then be overwritten.
fn create_temp(mut name: impl FnMut() -> PathBuf) -> io::Result<(File, PathBuf)> {
    let mut tries = 0;
    loop {
        let tmp = name();
        match File::create_new(&tmp) {
            Ok(file) => return Ok((file, tmp)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 5 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

fn fill(mut f: File, bytes: &[u8]) -> io::Result<()> {
    f.write_all(bytes)?;
    // Without this a power loss can leave the renamed file empty.
    f.sync_all()
}

fn replace(tmp: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(_) if cfg!(windows) && tries < RENAME_TRIES => {
                tries += 1;
                std::thread::sleep(RENAME_PAUSE);
            }
            Err(e) if !cfg!(windows) => return Err(e),
            // Overwriting would write through it.
            Err(e) if path.is_symlink() => return Err(e),
            // Still open elsewhere. Overwriting in place works when that
            // program lets others write, and it beats leaving the file stale.
            Err(_) => {
                std::fs::write(path, bytes)?;
                let _ = std::fs::remove_file(tmp);
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A unique directory under the system temp dir, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "onslicer-files-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn writes_and_overwrites_without_leftovers() {
        let t = TempDir::new();
        let path = t.0.join("a").join("part.stl");
        write_sync(&path, b"one").unwrap();
        write_sync(&path, b"two, longer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two, longer");
        assert_eq!(names(path.parent().unwrap()), ["part.stl"]);
    }

    #[test]
    fn a_failed_write_leaves_the_old_file_and_no_temp_file() {
        let t = TempDir::new();
        // A directory in the way: neither a rename nor a write can replace it.
        let path = t.0.join("busy");
        std::fs::create_dir_all(path.join("inside")).unwrap();
        assert!(write_sync(&path, b"x").is_err());
        assert!(path.join("inside").is_dir());
        assert_eq!(names(&t.0), ["busy"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_replaced_and_never_followed() {
        use std::os::unix::fs::symlink;
        let t = TempDir::new();
        let theirs = t.0.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        let secret = theirs.join("secret");
        std::fs::write(&secret, b"secret").unwrap();
        let file = t.0.join("lid.stl");
        symlink(&secret, &file).unwrap();
        assert!(tauri::async_runtime::block_on(read_real(&file)).is_err());
        write_sync(&file, b"mesh").unwrap();
        assert!(!file.is_symlink());
        assert_eq!(std::fs::read(&secret).unwrap(), b"secret");
        symlink(&theirs, t.0.join("prev")).unwrap();
        assert!(real_dir(&t.0, "prev").is_err());
        let own = real_dir(&t.0, "own").unwrap();
        assert_eq!(real_dir(&t.0, "own").unwrap(), own);
    }

    #[test]
    fn a_temp_file_is_always_a_new_one() {
        let t = TempDir::new();
        let taken = t.0.join("taken");
        std::fs::write(&taken, b"mine").unwrap();
        let mut paths = vec![t.0.join("free"), taken.clone()];
        let (file, tmp) = create_temp(|| paths.pop().unwrap()).unwrap();
        fill(file, b"x").unwrap();
        assert_eq!(tmp, t.0.join("free"));
        // Gives up in the end, and leaves the file alone.
        assert!(create_temp(|| taken.clone()).is_err());
        assert_eq!(std::fs::read(&taken).unwrap(), b"mine");
        assert_ne!(temp_path(&taken), temp_path(&taken));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_temp_name_is_not_followed() {
        let t = TempDir::new();
        let victim = t.0.join("victim");
        std::fs::write(&victim, b"mine").unwrap();
        let link = t.0.join("link");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        // Also one that leads nowhere yet.
        let dangling = t.0.join("dangling");
        std::os::unix::fs::symlink(t.0.join("nowhere"), &dangling).unwrap();
        let mut paths = vec![t.0.join("free"), dangling, link];
        let (file, tmp) = create_temp(|| paths.pop().unwrap()).unwrap();
        fill(file, b"x").unwrap();
        assert_eq!(tmp, t.0.join("free"));
        assert_eq!(std::fs::read(&victim).unwrap(), b"mine");
        assert!(!t.0.join("nowhere").exists());
    }

    /// A link at the target itself is replaced, not written through.
    #[cfg(unix)]
    #[test]
    fn a_link_at_the_target_is_replaced() {
        let t = TempDir::new();
        let victim = t.0.join("victim");
        std::fs::write(&victim, b"mine").unwrap();
        let path = t.0.join("part.stl");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        write_sync(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"mine");
        assert!(!std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_dir_is_closed_to_others_also_when_it_exists() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let t = TempDir::new();
        let new = t.0.join("a").join("new");
        private_dir(&new).unwrap();
        assert_eq!(mode(&new), 0o700);
        let old = t.0.join("old");
        std::fs::create_dir(&old).unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(old.join("file"), b"kept").unwrap();
        private_dir(&old).unwrap();
        assert_eq!(mode(&old), 0o700);
        assert_eq!(std::fs::read(old.join("file")).unwrap(), b"kept");
    }

    /// How a program that opens files with the C runtime (fopen) shares them:
    /// others may read and write, but not delete or rename over it.
    #[cfg(windows)]
    #[test]
    fn overwrites_a_file_a_slicer_holds_open() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new();
        let path = t.0.join("part.stl");
        write_sync(&path, b"old").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(&path)
            .unwrap();
        write_sync(&path, b"new").unwrap();
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(names(&t.0), ["part.stl"]);
    }

    /// A reader that lets go in time only delays the rename.
    #[cfg(windows)]
    #[test]
    fn waits_for_a_reader_that_shares_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new();
        let path = t.0.join("part.stl");
        write_sync(&path, b"old").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        write_sync(&path, b"new").unwrap();
        release.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }
}
