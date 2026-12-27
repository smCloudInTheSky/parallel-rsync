//! A uniquely named temporary directory that is removed when dropped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const NAME_ATTEMPTS: u32 = 100;

/// A temporary directory under [`std::env::temp_dir`].
///
/// The directory is removed recursively by [`Drop`]. Callers must therefore
/// return normally (rather than calling [`std::process::exit`]) for cleanup to
/// happen; the binary does this so every exit path removes the directory.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if no unique directory can be created.
    pub fn new(prefix: &str) -> io::Result<Self> {
        let base = std::env::temp_dir();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();

        for attempt in 0..NAME_ATTEMPTS {
            let candidate = base.join(format!(
                "{prefix}-{}-{timestamp}-{attempt}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique temporary directory",
        ))
    }

    /// The directory path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_removes_the_directory() {
        let temp = TempDir::new("prsync-test").expect("temporary directory");
        let path = temp.path().to_path_buf();
        assert!(path.is_dir());
        drop(temp);
        assert!(!path.exists());
    }

    #[test]
    fn creates_distinct_directories() {
        let first = TempDir::new("prsync-test").expect("first directory");
        let second = TempDir::new("prsync-test").expect("second directory");
        assert_ne!(first.path(), second.path());
    }
}
