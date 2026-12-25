//! Whole-file writes that a reader never sees half done: the bytes go to a
//! temporary file next to the target, which is then renamed over it. A slicer
//! reloading an export, or a crash in the middle of a write, gets the old
//! file or the new one.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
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
    let tmp = temp_path(path);
    let done = write_new(&tmp, bytes).and_then(|()| replace(&tmp, path, bytes));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// A name in the same directory (so the rename stays on one volume) that no
/// other write uses and no cache file name starts with.
fn temp_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".onslicer-{}-{n}.tmp", std::process::id()))
}

fn write_new(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = std::fs::File::create(tmp)?;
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
