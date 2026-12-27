//! Command-line parsing for `prsync`.
//!
//! The surface deliberately mirrors the original shell script: optional
//! leading `--parallel=N`, `--retries=N`, and `--list` arguments are consumed
//! by `prsync`, and every other argument is forwarded to rsync untouched.

use std::ffi::OsString;
use std::num::NonZeroUsize;

/// Parallelism used when the CPU count cannot be determined.
pub const FALLBACK_PARALLELISM: usize = 10;

/// Retries used when `--retries` is not supplied.
pub const FALLBACK_RETRIES: usize = 2;

/// Short usage line shown when an option value is rejected.
pub const USAGE: &str = "usage: prsync [--parallel=N] [--retries=N] [--list] [rsync args...]";

/// Commands handled before any logging or transfer setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlyCommand {
    Help,
    Version,
}

const PARALLEL_PREFIX: &[u8] = b"--parallel=";
const RETRIES_PREFIX: &[u8] = b"--retries=";
const LIST_FLAG: &[u8] = b"--list";

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Maximum number of rsync processes to run at once.
    pub parallelism: usize,
    /// Number of times a transiently failing chunk is retried.
    pub retries: usize,
    /// List the entries that would be transferred, without transferring.
    pub list: bool,
    /// Arguments forwarded verbatim to every rsync invocation.
    pub rsync_args: Vec<OsString>,
}

/// A command-line error. The message already contains the usage hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The human-readable error text.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Parses the arguments that follow the program name.
///
/// Leading `--parallel=N`, `--retries=N`, and `--list` arguments are consumed
/// in any order; everything else is passed through to rsync.
///
/// # Errors
///
/// Returns an error when `--parallel` is not a positive integer or
/// `--retries` is not a non-negative integer.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Options, Error> {
    let mut args: Vec<OsString> = args.into_iter().collect();
    let mut parallelism = default_parallelism();
    let mut retries = FALLBACK_RETRIES;
    let mut list = false;

    while let Some(first) = args.first() {
        let bytes = first.as_encoded_bytes();

        if let Some(raw) = bytes.strip_prefix(PARALLEL_PREFIX) {
            parallelism = parse_positive(raw, "--parallel")?;
            args.remove(0);
        } else if let Some(raw) = bytes.strip_prefix(RETRIES_PREFIX) {
            retries = parse_count(raw, "--retries")?;
            args.remove(0);
        } else if bytes == LIST_FLAG {
            list = true;
            args.remove(0);
        } else {
            break;
        }
    }

    Ok(Options {
        parallelism,
        retries,
        list,
        rsync_args: args,
    })
}

fn parse_positive(raw: &[u8], option: &str) -> Result<usize, Error> {
    match parse_count(raw, option)? {
        0 => Err(Error::new(format!(
            "invalid {option} value `{}`: expected a positive integer\n{USAGE}",
            String::from_utf8_lossy(raw)
        ))),
        value => Ok(value),
    }
}

fn parse_count(raw: &[u8], option: &str) -> Result<usize, Error> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
        .ok_or_else(|| {
            Error::new(format!(
                "invalid {option} value `{}`: expected a non-negative integer\n{USAGE}",
                String::from_utf8_lossy(raw)
            ))
        })
}

/// Recognizes `prsync`'s own help and version commands.
///
/// Only a leading token is considered, so rsync option values and arguments
/// after `--` are never mistaken for prsync commands.
pub fn early_command(args: &[OsString]) -> Option<EarlyCommand> {
    match args.first()?.as_encoded_bytes() {
        b"help" | b"--help" | b"-h" => Some(EarlyCommand::Help),
        b"version" | b"--version" | b"-V" => Some(EarlyCommand::Version),
        _ => None,
    }
}

/// Prints prsync's help text.
pub fn print_help() {
    println!(
        "\
prsync {version}
{description}

Usage:
  prsync [PRSYNC OPTIONS] [rsync args...]
  prsync help
  prsync version

PRSYNC OPTIONS (must come before rsync arguments):
  --parallel=N    Run at most N rsync processes at once
                  (default: available CPUs, fallback {fallback})
  --retries=N     Retry transient rsync failures N times (default: {retries})
  --list          List the entries that would be transferred, then exit
  -h, --help      Show this help
  -V, --version   Show version information

All other arguments are passed to rsync verbatim. Exactly one source and one
destination are supported, matching rsync --files-from semantics.

Examples:
  prsync --parallel=8 -av --progress user@example.com:/data/ /backup/
  prsync --list --recursive user@example.com:/data/
  prsync -av /local/html user@example.com:/backup/

Every transfer writes a hidden timestamped log file in the current directory:
  .prsync-YYYYMMDDTHHMMSSZ-PID-N.log

Exit status: 0 on success, 1 on a runtime error, 2 on a usage error, otherwise
the first failing rsync exit code. SIGINT/SIGTERM exit with 128+signal.",
        version = env!("CARGO_PKG_VERSION"),
        description = env!("CARGO_PKG_DESCRIPTION"),
        fallback = FALLBACK_PARALLELISM,
        retries = FALLBACK_RETRIES,
    );
}

/// Prints prsync's version information.
pub fn print_version() {
    println!("prsync {}", env!("CARGO_PKG_VERSION"));
    println!("{}", env!("CARGO_PKG_DESCRIPTION"));
    if let Some(repository) = option_env!("CARGO_PKG_REPOSITORY")
        && !repository.is_empty()
    {
        println!("repository: {repository}");
    }
    println!("license: {}", env!("CARGO_PKG_LICENSE"));
}

/// Returns the number of available CPUs, or [`FALLBACK_PARALLELISM`].
pub fn default_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(FALLBACK_PARALLELISM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Options, Error> {
        parse(args.iter().map(OsString::from))
    }

    fn os_strings(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn forwards_rsync_arguments_verbatim() {
        let options = parse_strs(&["--parallel=4", "--archive", "a b", "host:/src/", "/dst/"])
            .expect("valid command line");
        assert_eq!(options.parallelism, 4);
        assert_eq!(options.retries, FALLBACK_RETRIES);
        assert!(!options.list);
        assert_eq!(
            options.rsync_args,
            ["--archive", "a b", "host:/src/", "/dst/"]
                .map(OsString::from)
                .to_vec()
        );
    }

    #[test]
    fn only_consumes_leading_prsync_options() {
        let options =
            parse_strs(&["--archive", "--parallel=4", "src", "dst"]).expect("valid command line");
        assert_eq!(options.parallelism, default_parallelism());
        assert_eq!(
            options.rsync_args,
            ["--archive", "--parallel=4", "src", "dst"]
                .map(OsString::from)
                .to_vec()
        );
    }

    #[test]
    fn accepts_multiple_leading_options_in_any_order() {
        let options = parse_strs(&["--retries=0", "--list", "--parallel=8", "-r", "src", "dst"])
            .expect("valid command line");
        assert_eq!(options.parallelism, 8);
        assert_eq!(options.retries, 0);
        assert!(options.list);
        assert_eq!(
            options.rsync_args,
            ["-r", "src", "dst"].map(OsString::from).to_vec()
        );
    }

    #[test]
    fn rejects_zero_parallelism() {
        assert!(parse_strs(&["--parallel=0", "src", "dst"]).is_err());
    }

    #[test]
    fn rejects_negative_and_non_numeric() {
        assert!(parse_strs(&["--parallel=-1", "src", "dst"]).is_err());
        assert!(parse_strs(&["--parallel=two", "src", "dst"]).is_err());
        assert!(parse_strs(&["--parallel=", "src", "dst"]).is_err());
        assert!(parse_strs(&["--retries=-1", "src", "dst"]).is_err());
        assert!(parse_strs(&["--retries=many", "src", "dst"]).is_err());
    }

    #[test]
    fn accepts_large_positive_value() {
        let options = parse_strs(&["--parallel=1000"]).expect("valid command line");
        assert_eq!(options.parallelism, 1000);
        assert!(options.rsync_args.is_empty());
    }

    #[test]
    fn recognizes_leading_help_and_version_commands() {
        for args in [&["help"][..], &["--help"], &["-h"]] {
            assert_eq!(
                early_command(&os_strings(args)),
                Some(EarlyCommand::Help),
                "args were {args:?}"
            );
        }
        for args in [&["version"][..], &["--version"], &["-V"]] {
            assert_eq!(
                early_command(&os_strings(args)),
                Some(EarlyCommand::Version),
                "args were {args:?}"
            );
        }
    }

    #[test]
    fn does_not_hijack_option_values_or_arguments_after_a_terminator() {
        let cases = [
            &["--exclude", "--help", "src", "dst"][..],
            &["-a", "--", "--version", "dst"],
            &["-a", "src", "dst", "--help"],
            &["--archive", "--version", "src", "dst"],
        ];
        for args in cases {
            assert_eq!(early_command(&os_strings(args)), None, "args were {args:?}");
        }
        assert_eq!(early_command(&[]), None);
    }
}
