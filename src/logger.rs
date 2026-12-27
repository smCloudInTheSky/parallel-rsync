//! Timestamped run logs.
//!
//! Every transfer starts a hidden log file in the current directory, named
//! `.prsync-YYYYMMDDTHHMMSSZ-PID-N.log`. The log records prsync's decisions,
//! the commands it runs, chunk assignments, retries, and exit codes. It does
//! not replace rsync's live stdout/stderr, which stay attached to the terminal.
//!
//! Logging is best-effort: a failure to create or write the log is never
//! allowed to abort a transfer.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const NAME_ATTEMPTS: u32 = 100;

/// Severity used for a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// Normal progress and decisions.
    Info,
    /// Recoverable problems, retries, and interruptions.
    Warn,
    /// Final errors and failed chunks.
    Error,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

/// A timestamped log file, or a disabled logger.
#[derive(Debug)]
pub struct Logger {
    path: Option<PathBuf>,
    state: Mutex<Option<BufWriter<File>>>,
}

impl Logger {
    /// Creates a new hidden log file in `directory`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if no unique log file can be created.
    pub fn create(directory: &Path) -> io::Result<Self> {
        let now = UtcTime::now();

        for attempt in 0..NAME_ATTEMPTS {
            let name = format!(
                ".prsync-{}-{}-{attempt}.log",
                now.filename_fragment(),
                std::process::id()
            );
            let path = directory.join(name);
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => {
                    return Ok(Self {
                        path: Some(path),
                        state: Mutex::new(Some(BufWriter::new(file))),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique log file",
        ))
    }

    /// A logger that discards every line.
    pub fn disabled() -> Self {
        Self {
            path: None,
            state: Mutex::new(None),
        }
    }

    /// The log file path, if logging is enabled.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Writes one timestamped line. Write failures are ignored.
    pub fn log(&self, level: LogLevel, message: impl AsRef<str>) {
        let timestamp = UtcTime::now().timestamp();
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(writer) = state.as_mut() {
            let _ = writeln!(
                writer,
                "{timestamp} {level} {message}",
                level = level.as_str(),
                message = message.as_ref()
            );
            let _ = writer.flush();
        }
    }

    /// Flushes buffered output.
    pub fn flush(&self) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(writer) = state.as_mut() {
            let _ = writer.flush();
        }
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        if let Ok(state) = self.state.get_mut()
            && let Some(writer) = state.as_mut()
        {
            let _ = writer.flush();
        }
    }
}

/// A UTC wall-clock time formatted for log lines and filenames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UtcTime {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millisecond: u32,
}

impl UtcTime {
    fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }

    fn from_system_time(time: SystemTime) -> Self {
        let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        let seconds = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
        let days = seconds.div_euclid(86_400);
        let seconds_of_day = seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);

        Self {
            year,
            month,
            day,
            hour: (seconds_of_day / 3_600) as u32,
            minute: ((seconds_of_day % 3_600) / 60) as u32,
            second: (seconds_of_day % 60) as u32,
            millisecond: duration.subsec_millis(),
        }
    }

    /// `1970-01-01T00:00:00.000Z`
    fn timestamp(self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millisecond
        )
    }

    /// `19700101T000000Z`
    fn filename_fragment(self) -> String {
        format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Converts days since 1970-01-01 into a civil UTC date.
///
/// This is Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };

    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;
    use std::fs;

    #[test]
    fn formats_the_epoch() {
        let time = UtcTime::from_system_time(UNIX_EPOCH);
        assert_eq!(time.timestamp(), "1970-01-01T00:00:00.000Z");
        assert_eq!(time.filename_fragment(), "19700101T000000Z");
    }

    #[test]
    fn formats_a_known_date() {
        let time =
            UtcTime::from_system_time(UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000));
        assert_eq!(time.timestamp(), "2001-09-09T01:46:40.000Z");
    }

    #[test]
    fn creates_a_hidden_timestamped_log() {
        let temp = TempDir::new("logger-test").expect("temporary directory");
        let logger = Logger::create(temp.path()).expect("create logger");
        let path = logger.path().expect("enabled logger").to_path_buf();

        let name = path.file_name().expect("log file name").to_string_lossy();
        assert!(name.starts_with(".prsync-"), "name was {name}");
        assert!(name.ends_with(".log"), "name was {name}");

        logger.log(LogLevel::Info, "hello from the test");
        logger.flush();
        drop(logger);

        let contents = fs::read_to_string(&path).expect("read log file");
        assert!(contents.contains("INFO"), "log was:\n{contents}");
        assert!(
            contents.contains("hello from the test"),
            "log was:\n{contents}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path)
                .expect("log metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "log must be private");
        }
    }

    #[test]
    fn disabled_logger_writes_nothing() {
        let logger = Logger::disabled();
        assert!(logger.path().is_none());
        logger.log(LogLevel::Error, "discarded");
        logger.flush();
    }
}
