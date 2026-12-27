//! Orchestration of the `prsync` binary.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use crate::chunks;
use crate::cli;
use crate::console::{GREEN, ORANGE, RED, RESET};
use crate::failure::Failure;
use crate::listing::{self, FileEntry};
use crate::logger::{LogLevel, Logger};
use crate::rsync_args::{Mode, Plan, PlanOptions};
use crate::signals;
use crate::tempdir::TempDir;
use crate::transfer::{self, WaitResult};

/// Runs `prsync` with the arguments that follow the program name.
pub fn run(args: Vec<OsString>) -> ExitCode {
    if let Some(command) = cli::early_command(&args) {
        match command {
            cli::EarlyCommand::Help => cli::print_help(),
            cli::EarlyCommand::Version => cli::print_version(),
        }
        return ExitCode::SUCCESS;
    }

    let logger = create_logger();
    let code = match run_logged(args, &logger) {
        Ok(code) => code,
        Err(failure) => {
            logger.log(LogLevel::Error, format!("ERROR: {}", failure.message));
            eprintln!("{RED}ERROR: {}{RESET}", failure.message);
            failure.code
        }
    };
    logger.flush();
    ExitCode::from(code)
}

fn create_logger() -> Logger {
    match Logger::create(Path::new(".")) {
        Ok(logger) => {
            if let Some(path) = logger.path() {
                eprintln!("{GREEN}INFO: Writing log to {}{RESET}", path.display());
            }
            logger
        }
        Err(error) => {
            eprintln!("{ORANGE}WARN: could not create a log file: {error}{RESET}");
            Logger::disabled()
        }
    }
}

fn run_logged(args: Vec<OsString>, logger: &Logger) -> Result<u8, Failure> {
    logger.log(
        LogLevel::Info,
        format!("prsync {} starting", env!("CARGO_PKG_VERSION")),
    );
    logger.log(LogLevel::Info, format!("argv: {args:?}"));
    if let Ok(cwd) = std::env::current_dir() {
        logger.log(
            LogLevel::Info,
            format!("working directory: {}", cwd.display()),
        );
    }

    let options = cli::parse(args).map_err(|error| Failure::usage(error.to_string()))?;
    logger.log(
        LogLevel::Info,
        format!(
            "parallelism={} retries={} list={}",
            options.parallelism, options.retries, options.list
        ),
    );

    signals::install().map_err(|error| Failure::io("could not install a signal handler", error))?;

    let temp = TempDir::new("prsync")
        .map_err(|error| Failure::io("could not create a temporary directory", error))?;
    logger.log(
        LogLevel::Info,
        format!("temporary directory: {}", temp.path().display()),
    );

    let mode = if options.list {
        Mode::List
    } else {
        Mode::Transfer
    };
    let control_path = temp.path().join("ssh-%C");
    let allow_ssh_control = std::env::var_os("RSYNC_RSH").is_none();
    let plan = Plan::build(
        options.rsync_args,
        mode,
        PlanOptions {
            log_file: logger.path().and_then(Path::file_name),
            ssh_control_path: allow_ssh_control.then_some(control_path.as_path()),
        },
    )
    .map_err(|error| Failure::usage(format!("{error}\n{}", cli::USAGE)))?;
    if plan.is_multiplexed() {
        logger.log(LogLevel::Info, "ssh connection multiplexing: enabled");
    }
    if let Some(name) = logger.path().and_then(Path::file_name) {
        logger.log(
            LogLevel::Info,
            format!("excluding own log file: {}", name.to_string_lossy()),
        );
    }

    if options.list {
        return list(&plan, &temp, logger);
    }

    println!(
        "{GREEN}INFO: Using up to {} processes for transfer ...{RESET}",
        options.parallelism
    );
    println!("{GREEN}INFO: Determining file list for transfer ...{RESET}");

    let started = Instant::now();
    let files = list_files(plan.args(), &temp, logger)?;
    let total_size: u64 = files.iter().map(|file| file.size).sum();
    println!(
        "{GREEN}INFO: {} ({} MB) files to transfer.{RESET}",
        files.len(),
        total_size / (1024 * 1024)
    );
    logger.log(
        LogLevel::Info,
        format!("{} files, {} bytes to transfer", files.len(), total_size),
    );

    if files.is_empty() {
        println!("{ORANGE}WARN: Nothing to transfer :){RESET}");
        logger.log(LogLevel::Warn, "nothing to transfer");
        return Ok(0);
    }

    println!("{GREEN}INFO: Distributing files into chunks ...{RESET}");
    let chunks = chunks::assign(&files, options.parallelism);
    for (index, chunk) in chunks.iter().enumerate() {
        logger.log(
            LogLevel::Info,
            format!(
                "chunk {index}: {} files, {} bytes",
                chunk.paths.len(),
                chunk.total_size
            ),
        );
    }

    let transfer_args = plan.transfer_args();
    logger.log(
        LogLevel::Info,
        format!("chunk command: rsync --files-from=<chunk> {transfer_args:?}"),
    );
    let outcome = transfer::run_transfers(
        &chunks,
        &transfer_args,
        &temp,
        options.parallelism,
        options.retries,
        logger,
    )?;

    let elapsed = started.elapsed().as_secs();
    println!("{GREEN}DONE ({elapsed}s){RESET}");
    logger.log(
        LogLevel::Info,
        format!(
            "finished in {elapsed}s; {} of {} chunks failed",
            outcome.failures,
            chunks.len()
        ),
    );

    match outcome.first_code {
        None => Ok(0),
        Some(code) => {
            eprintln!(
                "{RED}ERROR: {} of {} chunks failed; first rsync exit code: {code}{RESET}",
                outcome.failures,
                chunks.len()
            );
            logger.log(
                LogLevel::Error,
                format!(
                    "{} of {} chunks failed; first rsync exit code: {code}",
                    outcome.failures,
                    chunks.len()
                ),
            );
            Ok(code)
        }
    }
}

/// Runs the dry-run listing pass for `--list` and prints every entry.
///
/// Informational lines go to stderr so stdout stays a machine-readable
/// `size<TAB>path` stream.
fn list(plan: &Plan, temp: &TempDir, logger: &Logger) -> Result<u8, Failure> {
    let destination = temp.path().join("list-destination");
    fs::create_dir(&destination)
        .map_err(|error| Failure::io("could not create the listing destination", error))?;

    eprintln!("{GREEN}INFO: Determining file list for transfer ...{RESET}");
    logger.log(LogLevel::Info, "listing mode");
    let listing_args = plan.listing_only_args(destination.as_os_str());
    let files = list_files(&listing_args, temp, logger)?;
    let total_size: u64 = files.iter().map(|file| file.size).sum();

    eprintln!(
        "{GREEN}INFO: {} ({} MB) files.{RESET}",
        files.len(),
        total_size / (1024 * 1024)
    );
    logger.log(
        LogLevel::Info,
        format!("listed {} entries, {} bytes", files.len(), total_size),
    );
    for file in &files {
        println!("{}\t{}", file.size, file.path.to_string_lossy());
    }

    Ok(0)
}

/// Runs the dry-run listing pass and parses its result.
///
/// stdout and stderr are redirected to files in `temp` so the child can be
/// polled for interrupts. rsync's diagnostics are forwarded to our stderr,
/// unlike the original script which discarded them.
fn list_files(
    args: &[OsString],
    temp: &TempDir,
    logger: &Logger,
) -> Result<Vec<FileEntry>, Failure> {
    let listing_path = temp.path().join("files.all");
    let diagnostics_path = temp.path().join("rsync-stderr");

    logger.log(
        LogLevel::Info,
        format!("run listing: rsync {args:?} --out-format=%l %n --no-v --dry-run"),
    );

    let listing = File::create(&listing_path)
        .map_err(|error| Failure::io("could not create the listing file", error))?;
    let diagnostics = File::create(&diagnostics_path)
        .map_err(|error| Failure::io("could not create the diagnostics file", error))?;

    let mut child = Command::new("rsync")
        .args(args)
        .arg("--out-format=%l %n")
        .arg("--no-v")
        .arg("--dry-run")
        .stdin(Stdio::inherit())
        .stdout(Stdio::from(listing))
        .stderr(Stdio::from(diagnostics))
        .spawn()
        .map_err(|error| Failure::runtime(format!("could not run rsync: {error}")))?;

    let status = match transfer::wait_for(&mut child)? {
        WaitResult::Exited(status) => status,
        WaitResult::Interrupted(signal) => {
            logger.log(
                LogLevel::Warn,
                format!("listing interrupted by signal {signal}"),
            );
            return Err(Failure::interrupted(signal));
        }
    };
    logger.log(LogLevel::Info, format!("listing exit status: {status}"));

    let diagnostics = fs::read(&diagnostics_path)
        .map_err(|error| Failure::io("could not read rsync diagnostics", error))?;
    if !diagnostics.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&diagnostics));
        log_bytes(logger, LogLevel::Warn, "listing stderr", &diagnostics);
    }

    if !status.success() {
        let code = transfer::status_code(status);
        return Err(Failure::new(
            format!("rsync listing pass failed with exit code {code}"),
            code,
        ));
    }

    let listing = File::open(&listing_path)
        .map_err(|error| Failure::io("could not open the listing file", error))?;
    let entries = listing::read(BufReader::new(listing))
        .map_err(|error| Failure::io("could not read the rsync listing", error))?;
    logger.log(
        LogLevel::Info,
        format!("listing produced {} entries", entries.len()),
    );
    Ok(entries)
}

fn log_bytes(logger: &Logger, level: LogLevel, prefix: &str, bytes: &[u8]) {
    for line in String::from_utf8_lossy(bytes).lines() {
        logger.log(level, format!("{prefix}: {line}"));
    }
}
