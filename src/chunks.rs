//! Greedy longest-processing-time assignment of entries to transfer chunks.
//!
//! Entries are sorted by size descending and each one is placed in the chunk
//! with the smallest running total. This yields the classic LPT bound: no
//! chunk exceeds the average chunk load by more than the largest entry.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use crate::listing::FileEntry;

/// A group of paths transferred by a single rsync process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Paths to pass to rsync via `--files-from`.
    pub paths: Vec<OsString>,
    /// Sum of the entry sizes assigned to this chunk.
    pub total_size: u64,
}

/// Assigns every entry to one of at most `parallelism` chunks.
///
/// The chunk count is clamped to the number of entries, so no empty chunk is
/// ever produced. An empty input yields no chunks.
pub fn assign(files: &[FileEntry], parallelism: usize) -> Vec<Chunk> {
    if files.is_empty() {
        return Vec::new();
    }

    let chunk_count = parallelism.max(1).min(files.len());
    let capacity = files.len().div_ceil(chunk_count);

    let mut sorted: Vec<&FileEntry> = files.iter().collect();
    sorted.sort_by(|left, right| {
        right
            .size
            .cmp(&left.size)
            .then_with(|| left.path.cmp(&right.path))
    });

    let mut chunks: Vec<Chunk> = (0..chunk_count)
        .map(|_| Chunk {
            paths: Vec::with_capacity(capacity),
            total_size: 0,
        })
        .collect();

    for file in sorted {
        let mut lightest = 0;
        for index in 1..chunks.len() {
            if chunks[index].total_size < chunks[lightest].total_size {
                lightest = index;
            }
        }
        chunks[lightest].total_size += file.size;
        chunks[lightest].paths.push(transfer_path(&file.path));
    }

    chunks
}

/// Removes the trailing slash rsync uses to mark a directory entry, and
/// prefixes names that rsync's `--files-from` parser would treat as comments.
///
/// `--files-from` treats `dir/` as "copy this directory recursively", while
/// `dir` only creates the directory. Since every file is listed explicitly,
/// keeping the slash would make a chunk transfer other chunks' files.
///
/// `--files-from` also skips lines beginning with `#` or `;`, so those names
/// are anchored with a leading `./` to keep them as literal paths.
fn transfer_path(path: &OsStr) -> OsString {
    let bytes = path.as_bytes();
    let end = bytes
        .iter()
        .rposition(|&byte| byte != b'/')
        .map_or(0, |index| index + 1);
    let trimmed = if end == 0 || end == bytes.len() {
        bytes
    } else {
        &bytes[..end]
    };

    let mut out = Vec::with_capacity(trimmed.len() + 2);
    if matches!(trimmed.first(), Some(b'#' | b';')) {
        out.extend_from_slice(b"./");
    }
    out.extend_from_slice(trimmed);
    OsString::from_vec(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(sizes: &[u64]) -> Vec<FileEntry> {
        sizes
            .iter()
            .enumerate()
            .map(|(index, &size)| FileEntry {
                size,
                path: OsString::from(format!("file-{index}")),
            })
            .collect()
    }

    #[test]
    fn assigns_every_file_once_and_respects_the_lpt_bound() {
        let sizes = [900, 800, 700, 600, 500, 400, 300, 200, 100, 50];
        let input = files(&sizes);
        let parallelism = 4;
        let chunks = assign(&input, parallelism);

        assert_eq!(chunks.len(), parallelism);

        let total: u64 = input.iter().map(|file| file.size).sum();
        let largest = input.iter().map(|file| file.size).max().unwrap_or(0);
        let bound = total.div_ceil(parallelism as u64) + largest;

        let mut assigned = Vec::new();
        for chunk in &chunks {
            assert!(!chunk.paths.is_empty(), "chunks must never be empty");
            assert!(
                chunk.total_size <= bound,
                "chunk load {} exceeds LPT bound {bound}",
                chunk.total_size
            );
            let sum: u64 = chunk
                .paths
                .iter()
                .map(|path| {
                    input
                        .iter()
                        .find(|file| &file.path == path)
                        .expect("assigned path exists")
                        .size
                })
                .sum();
            assert_eq!(sum, chunk.total_size, "chunk total matches its files");
            assigned.extend(chunk.paths.iter().cloned());
        }

        assigned.sort();
        let mut expected: Vec<OsString> = input.iter().map(|file| file.path.clone()).collect();
        expected.sort();
        assert_eq!(assigned, expected, "every file is assigned exactly once");
    }

    #[test]
    fn clamps_parallelism_to_the_number_of_files() {
        let input = files(&[10, 20]);
        let chunks = assign(&input, 64);
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|chunk| !chunk.paths.is_empty()));
    }

    #[test]
    fn returns_no_chunks_for_an_empty_list() {
        assert!(assign(&[], 8).is_empty());
    }

    #[test]
    fn handles_a_single_file() {
        let chunks = assign(&files(&[7]), 1);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].total_size, 7);
        assert_eq!(chunks[0].paths.len(), 1);
    }

    #[test]
    fn strips_directory_markers_from_chunk_paths() {
        let input = vec![
            FileEntry {
                size: 4096,
                path: OsString::from("dir/"),
            },
            FileEntry {
                size: 1,
                path: OsString::from("dir/file.txt"),
            },
        ];

        let chunks = assign(&input, 1);
        assert_eq!(
            chunks[0].paths,
            [OsString::from("dir"), OsString::from("dir/file.txt")]
        );
    }

    #[test]
    fn anchors_paths_that_files_from_would_treat_as_comments() {
        let input = vec![
            FileEntry {
                size: 1,
                path: OsString::from("#hash.txt"),
            },
            FileEntry {
                size: 1,
                path: OsString::from(";semi.txt"),
            },
            FileEntry {
                size: 1,
                path: OsString::from("normal.txt"),
            },
        ];

        let chunks = assign(&input, 1);
        assert_eq!(
            chunks[0].paths,
            [
                OsString::from("./#hash.txt"),
                OsString::from("./;semi.txt"),
                OsString::from("normal.txt"),
            ]
        );
    }

    #[test]
    fn anchors_comment_like_directories_without_keeping_the_slash() {
        let input = vec![FileEntry {
            size: 0,
            path: OsString::from("#dir/"),
        }];

        let chunks = assign(&input, 1);
        assert_eq!(chunks[0].paths, [OsString::from("./#dir")]);
    }
}
