//! Chunk execution, retries, and child-process supervision.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::chunks;
use crate::console::{GREEN, ORANGE, RED, RESET};
use crate::failure::Failure;
use crate::logger::{LogLevel, Logger};
use crate::signals::{self, POLL_INTERVAL};
use crate::tempdir::TempDir;

/// Base delay between retries of a transiently failed chunk.
const RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

/// Summary of the chunk transfers that ran.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Number of failed chunks.
    pub failures: usize,
    /// Exit code of the first failed chunk, in worker order.
    pub first_code: Option<u8>,
}

impl Outcome {
    fn record_failure(&mut self, code: u8) {
        self.failures += 1;
        self.first_code.get_or_insert(code);
    }

    fn merge(&mut self, other: Self) {
        self.failures += other.failures;
        if self.first_code.is_none() {
            self.first_code = other.first_code;
        }
    }
}

/// Writes the chunk files, then runs the transfers with bounded concurrency.
pub fn run_transfers(
    chunks: &[chunks::Chunk],
    args: &[OsString],
    temp: &TempDir,
    parallelism: usize,
    retries: usize,
    logger: &Logger,
) -> Result<Outcome, Failure> {
    let listing_paths: Vec<PathBuf> = (0..chunks.len())
        .map(|index| temp.path().join(format!("chunk.{index}")))
        .collect();

    for (path, chunk) in listing_paths.iter().zip(chunks) {
        write_chunk(path, &chunk.paths)?;
    }

    println!("{GREEN}INFO: Starting transfers ...{RESET}");
    logger.log(
        LogLevel::Info,
        format!(
            "starting transfers: {} chunks, up to {} workers, {} retries",
            chunks.len(),
            parallelism,
            retries
        ),
    );

    // One worker thread per chunk slot gives the requested concurrency
    // without ever starting more rsync processes than there are chunks.
    let worker_count = parallelism.min(listing_paths.len());
    let next = AtomicUsize::new(0);

    let outcome =
        std::thread::scope(|scope| {
            let mut workers = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                workers.push(scope.spawn(|| {
                    transfer_worker(&next, chunks, &listing_paths, args, retries, logger)
                }));
            }

            let mut outcome = Outcome::default();
            for worker in workers {
                match worker.join() {
                    Ok(worker_outcome) => outcome.merge(worker_outcome),
                    Err(_) => {
                        eprintln!("{RED}ERROR: a transfer worker panicked{RESET}");
                        logger.log(LogLevel::Error, "a transfer worker panicked");
                        outcome.record_failure(1);
                    }
                }
            }
            outcome
        });

    if let Some(signal) = signals::interrupted() {
        logger.log(
            LogLevel::Warn,
            format!("transfers interrupted by signal {signal}"),
        );
        return Err(Failure::interrupted(signal));
    }

    Ok(outcome)
}

/// Claims chunk indices until none remain, running one rsync at a time.
fn transfer_worker(
    next: &AtomicUsize,
    chunks: &[chunks::Chunk],
    listing_paths: &[PathBuf],
    args: &[OsString],
    retries: usize,
    logger: &Logger,
) -> Outcome {
    let mut outcome = Outcome::default();

    loop {
        if signals::interrupted().is_some() {
            break;
        }

        let index = next.fetch_add(1, Ordering::SeqCst);
        if index >= listing_paths.len() {
            break;
        }

        match run_chunk(index, &listing_paths[index], args, retries, logger) {
            ChunkResult::Succeeded => {
                logger.log(LogLevel::Info, format!("chunk {index}: succeeded"));
            }
            ChunkResult::Failed(code) => {
                logger.log(
                    LogLevel::Error,
                    format!("chunk {index}: failed with rsync exit code {code}"),
                );
                for path in &chunks[index].paths {
                    logger.log(
                        LogLevel::Error,
                        format!("chunk {index} path: {}", path.to_string_lossy()),
                    );
                }
                outcome.record_failure(code);
            }
            ChunkResult::Interrupted => {
                logger.log(LogLevel::Warn, format!("chunk {index}: interrupted"));
                break;
            }
        }
    }

    outcome
}

/// How a single chunk transfer ended.
enum ChunkResult {
    Succeeded,
    Failed(u8),
    Interrupted,
}

/// Runs one chunk, retrying transiently failing rsync invocations.
fn run_chunk(
    index: usize,
    listing: &Path,
    args: &[OsString],
    retries: usize,
    logger: &Logger,
) -> ChunkResult {
    let mut attempt = 0;

    loop {
        if signals::interrupted().is_some() {
            return ChunkResult::Interrupted;
        }

        logger.log(
            LogLevel::Info,
            format!(
                "chunk {index}: run: rsync --files-from={} {args:?}",
                listing.display()
            ),
        );

        match spawn_transfer(listing, args) {
            Ok(mut child) => match wait_for(&mut child) {
                Ok(WaitResult::Exited(status)) => {
                    if status.success() {
                        return ChunkResult::Succeeded;
                    }

                    let code = status_code(status);
                    if attempt < retries && is_retryable(code) {
                        attempt += 1;
                        if !retry_delay(logger, index, code, attempt, retries) {
                            return ChunkResult::Interrupted;
                        }
                        continue;
                    }
                    return ChunkResult::Failed(code);
                }
                Ok(WaitResult::Interrupted(_)) => return ChunkResult::Interrupted,
                Err(error) => {
                    eprintln!("{RED}ERROR: chunk {index}: {}{RESET}", error.message);
                    logger.log(
                        LogLevel::Error,
                        format!("chunk {index}: wait error: {}", error.message),
                    );
                    if attempt < retries {
                        attempt += 1;
                        if !retry_delay(logger, index, 1, attempt, retries) {
                            return ChunkResult::Interrupted;
                        }
                        continue;
                    }
                    return ChunkResult::Failed(1);
                }
            },
            Err(error) => {
                eprintln!("{RED}ERROR: could not start rsync for chunk {index}: {error}{RESET}");
                logger.log(
                    LogLevel::Error,
                    format!("chunk {index}: spawn error: {error}"),
                );
                if attempt < retries && error.kind() != io::ErrorKind::NotFound {
                    attempt += 1;
                    if !retry_delay(logger, index, 1, attempt, retries) {
                        return ChunkResult::Interrupted;
                    }
                    continue;
                }
                return ChunkResult::Failed(1);
            }
        }
    }
}

fn is_retryable(code: u8) -> bool {
    // 10: socket I/O error, 12: protocol stream error, 30/35: timeouts,
    // 255: ssh or other remote-shell failure.
    matches!(code, 10 | 12 | 30 | 35 | 255)
}

fn retry_delay(logger: &Logger, index: usize, code: u8, attempt: usize, retries: usize) -> bool {
    let factor = u32::try_from(attempt.min(5)).unwrap_or(5);
    let delay = RETRY_BASE_DELAY * factor;
    eprintln!(
        "{ORANGE}WARN: chunk {index} failed (rsync exit code {code}); \
         retrying in {}s ({attempt}/{retries}){RESET}",
        delay.as_secs()
    );
    logger.log(
        LogLevel::Warn,
        format!(
            "chunk {index}: rsync exit code {code}; retry {attempt}/{retries} in {}s",
            delay.as_secs()
        ),
    );
    signals::sleep_unless_interrupted(delay)
}

fn write_chunk(path: &Path, files: &[OsString]) -> Result<(), Failure> {
    let file =
        File::create(path).map_err(|error| Failure::io("could not create a chunk file", error))?;
    let mut writer = BufWriter::new(file);
    for entry in files {
        writer
            .write_all(entry.as_bytes())
            .and_then(|()| writer.write_all(b"\n"))
            .map_err(|error| Failure::io("could not write a chunk file", error))?;
    }
    writer
        .flush()
        .map_err(|error| Failure::io("could not write a chunk file", error))
}

fn spawn_transfer(listing: &Path, args: &[OsString]) -> io::Result<Child> {
    let mut files_from = OsString::from("--files-from=");
    files_from.push(listing.as_os_str());

    Command::new("rsync")
        .arg(files_from)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
}

/// How waiting for a child ended.
pub enum WaitResult {
    Exited(ExitStatus),
    Interrupted(i32),
}

/// Waits for a child while remaining responsive to SIGINT and SIGTERM.
///
/// When a signal arrives the child is killed and reaped before returning
/// [`WaitResult::Interrupted`].
pub fn wait_for(child: &mut Child) -> Result<WaitResult, Failure> {
    loop {
        if let Some(signal) = signals::interrupted() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(WaitResult::Interrupted(signal));
        }

        match child.try_wait() {
            Ok(Some(status)) => return Ok(WaitResult::Exited(status)),
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::io("failed while waiting for rsync", error));
            }
        }
    }
}

/// Maps an exit status to a process exit code.
pub fn status_code(status: ExitStatus) -> u8 {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .or_else(|| {
            status
                .signal()
                .and_then(|signal| u8::try_from(128 + signal).ok())
        })
        .unwrap_or(1)
}
