//! Whole-file writes that a reader never sees half done: the bytes go to a
//! temporary file next to the target, which is then renamed over it. A slicer
//! reloading an export, or a crash in the middle of a write, gets the old
//! file or the new one.

use std::fs::File;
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

fn write_sync(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(path)?;
    // Fails if that name is there, so it never writes through somebody's link.
    let file = File::options().write(true).create_new(true).open(&tmp)?;
    let done = write_all(file, bytes).and_then(|()| replace(&tmp, path, bytes));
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

/// Makes `dir` a folder that no other user of this computer can look into. On
/// Windows the folder above sees to that.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A name in the same directory (so the rename stays on one volume) that no
/// other write uses and no cache file name starts with.
fn temp_path(path: &Path) -> io::Result<PathBuf> {
    let n = getrandom::u64().map_err(io::Error::other)?;
    Ok(path.with_file_name(format!(".onslicer-{n:016x}.tmp")))
}

fn write_all(mut f: File, bytes: &[u8]) -> io::Result<()> {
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
            // Still open elsewhere. Overwriting in place works when that
            // program lets others write, and it beats leaving the file stale.
            Err(e) if path.is_symlink() => return Err(e),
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
    fn nobody_can_know_the_name_of_a_temp_file() {
        let path = Path::new("/a/lid.stl");
        assert_ne!(temp_path(path).unwrap(), temp_path(path).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_private_folder_is_closed_to_others_also_if_it_was_open() {
        use std::os::unix::fs::PermissionsExt;
        let t = TempDir::new();
        let dir = t.0.join("data");
        std::fs::create_dir(&dir).unwrap();
        for _ in 0..2 {
            private_dir(&dir).unwrap();
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            std::fs::remove_dir(&dir).unwrap();
        }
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
