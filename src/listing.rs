//! Parsing of rsync's dry-run listing.
//!
//! The listing pass is invoked with `--out-format="%l %n"`, which emits one
//! line per entry: the entry length in bytes, a single space, then the entry
//! name. Names may contain spaces, so each line is split at its first space
//! only. Lines that do not begin with a length (for example rsync's
//! `sending incremental file list` banner) are ignored.

use std::ffi::OsString;
use std::io::{self, BufRead};
use std::os::unix::ffi::OsStringExt;

/// One entry reported by the dry-run pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Length in bytes as reported by rsync's `%l`.
    pub size: u64,
    /// Path relative to the transfer root, exactly as rsync reported it.
    pub path: OsString,
}

/// Reads `size SP path` lines until EOF.
///
/// # Errors
///
/// Propagates any I/O error from `reader`.
pub fn read(mut reader: impl BufRead) -> io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    let mut line = Vec::new();

    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if let Some(entry) = parse_line(&line) {
            entries.push(entry);
        }
    }

    Ok(entries)
}

fn parse_line(line: &[u8]) -> Option<FileEntry> {
    let space = line.iter().position(|&byte| byte == b' ')?;
    let (size, rest) = line.split_at(space);
    let path = &rest[1..];

    if path.is_empty() {
        return None;
    }

    let size = std::str::from_utf8(size).ok()?.parse().ok()?;
    Some(FileEntry {
        size,
        path: OsString::from_vec(path.to_vec()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &[u8]) -> Vec<FileEntry> {
        read(input).expect("in-memory listing")
    }

    #[test]
    fn splits_once_so_paths_keep_their_spaces() {
        let entries = parse(b"42 a file with spaces.txt\n0 dir/sub dir/\n");
        assert_eq!(
            entries,
            [
                FileEntry {
                    size: 42,
                    path: OsString::from("a file with spaces.txt"),
                },
                FileEntry {
                    size: 0,
                    path: OsString::from("dir/sub dir/"),
                },
            ]
        );
    }

    #[test]
    fn ignores_lines_without_a_leading_size() {
        let entries = parse(b"sending incremental file list\n7 kept.txt\nnot a listing line\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, OsString::from("kept.txt"));
    }

    #[test]
    fn tolerates_crlf_line_endings() {
        let entries = parse(b"5 path.txt\r\n");
        assert_eq!(entries[0].path, OsString::from("path.txt"));
        assert_eq!(entries[0].size, 5);
    }

    #[test]
    fn ignores_empty_paths() {
        assert!(parse(b"5 \n").is_empty());
    }
}
