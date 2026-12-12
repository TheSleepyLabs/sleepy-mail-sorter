//! One run at a time. Uses an OS file lock (released automatically when the process
//! ends, even after a crash), so a "stale" lock file left behind never blocks anything:
//! the next run simply takes the lock again.

use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{Seek, Write};
use std::path::Path;

pub struct RunLock {
    _file: File,
}

#[derive(Debug)]
pub struct Busy(pub String);
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for Busy {}

pub fn acquire(path: &Path) -> Result<RunLock> {
    let mut file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            let pid = std::fs::read_to_string(path).unwrap_or_default();
            return Err(Busy(format!(
                "another Sleepy Mail Sorter run is busy (process {}); try again in a minute",
                pid.trim()
            ))
            .into());
        }
        Err(std::fs::TryLockError::Error(e)) => bail!("could not lock {}: {e}", path.display()),
    }
    // We hold the lock now: clear the file and write our PID so `Busy` can name it.
    file.set_len(0)?;
    file.rewind()?;
    write!(file, "{}", std::process::id())?;
    Ok(RunLock { _file: file })
}

/// Open (create) the lock file for reading and writing, without emptying it (another
/// run may hold it). Not append mode: on Windows an append-only handle has no plain
/// write access, and `LockFileEx` refuses such a handle ("Access is denied").
fn open_lock_file(path: &Path) -> Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("could not open {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_is_refused_then_free_again() {
        let dir = crate::testutil::temp_dir("lock");
        let p = dir.join("lock");
        let first = acquire(&p).unwrap();
        let err = acquire(&p).err().expect("second run must be refused");
        assert!(err.downcast_ref::<Busy>().is_some());
        drop(first);
        // A leftover lock file without a live owner doesn't block.
        assert!(p.exists());
        let _again = acquire(&p).unwrap();
    }
}
