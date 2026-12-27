//! End-to-end tests: run the built binary against local directories.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

/// A scratch directory removed when the test finishes.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after the epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "prsync-e2e-{label}-{}-{timestamp}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create scratch directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Node {
    Directory,
    File(Vec<u8>),
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Node> {
    let mut nodes = BTreeMap::new();
    collect(root, root, &mut nodes);
    nodes
}

fn collect(root: &Path, current: &Path, nodes: &mut BTreeMap<PathBuf, Node>) {
    for entry in fs::read_dir(current).expect("read directory") {
        let entry = entry.expect("directory entry");
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .expect("entry is below the root")
            .to_path_buf();
        let file_type = entry.file_type().expect("entry type");

        if file_type.is_dir() {
            nodes.insert(relative, Node::Directory);
            collect(root, &path, nodes);
        } else if file_type.is_file() {
            nodes.insert(relative, Node::File(fs::read(&path).expect("read file")));
        }
    }
}

fn prsync<I, S>(cwd: &Path, args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(env!("CARGO_BIN_EXE_prsync"))
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run prsync")
}

fn log_files(directory: &Path) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .expect("read scratch directory")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(".prsync-") && name.ends_with(".log"))
        })
        .collect()
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn syncs_a_local_tree_including_names_with_spaces() {
    let scratch = ScratchDir::new("sync");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");

    fs::create_dir_all(source.join("nested/deeper")).expect("create source tree");
    fs::create_dir(&destination).expect("create destination");
    fs::write(source.join("alpha.txt"), b"alpha\n").expect("write alpha");
    fs::write(source.join("file with spaces.txt"), b"space content\n")
        .expect("write file with spaces");
    fs::write(source.join("empty.txt"), b"").expect("write empty file");
    fs::write(
        source.join("nested/deeper/data.bin"),
        (0..=255u8).collect::<Vec<u8>>(),
    )
    .expect("write binary data");
    fs::write(source.join("nested/spaced name.txt"), b"nested spaces\n")
        .expect("write nested spaced name");

    let source_arg = source.join("");
    let destination_arg = destination.join("");

    let first = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=3"),
            OsStr::new("--recursive"),
            OsStr::new("--times"),
            source_arg.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&first, "first prsync");
    assert_eq!(
        snapshot(&source),
        snapshot(&destination),
        "source and destination trees must match"
    );

    let second = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=3"),
            OsStr::new("--recursive"),
            OsStr::new("--times"),
            source_arg.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&second, "second prsync");

    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.contains("Nothing to transfer"),
        "an immediate re-run must not transfer anything; stdout was:\n{stdout}"
    );
    assert_eq!(
        snapshot(&source),
        snapshot(&destination),
        "an immediate re-run must leave both trees unchanged"
    );
}

#[test]
fn preserves_the_source_basename_without_a_trailing_slash() {
    let scratch = ScratchDir::new("no-slash");
    let source = scratch.path().join("source");
    let source_tree = source.join("tree");
    let destination = scratch.path().join("destination");

    fs::create_dir_all(source_tree.join("nested")).expect("create source tree");
    fs::create_dir(source_tree.join("empty directory")).expect("create empty directory");
    fs::create_dir(&destination).expect("create destination");
    fs::write(source_tree.join("alpha.txt"), b"alpha\n").expect("write alpha");
    fs::write(source_tree.join("nested/beta.txt"), b"beta\n").expect("write beta");

    let destination_arg = destination.join("");
    let output = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=3"),
            OsStr::new("--archive"),
            source.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&output, "prsync without a source trailing slash");

    assert_eq!(
        snapshot(&source),
        snapshot(&destination.join("source")),
        "the source basename must be preserved in the destination"
    );
    assert!(
        destination.join("source/tree/empty directory").is_dir(),
        "listed empty directories must still be created"
    );
    assert!(
        !destination.join("alpha.txt").exists(),
        "files must not be flattened into the destination root"
    );
}

#[test]
fn lists_files_without_transferring() {
    let scratch = ScratchDir::new("list");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");

    fs::create_dir_all(source.join("nested")).expect("create source tree");
    fs::write(source.join("alpha.txt"), b"alpha\n").expect("write alpha");
    fs::write(source.join("nested/file with spaces.txt"), b"spaces\n").expect("write spaced file");

    let output = prsync(
        scratch.path(),
        [
            OsStr::new("--list"),
            OsStr::new("--recursive"),
            source.as_os_str(),
        ],
    );
    assert_success(&output, "prsync --list");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("alpha.txt"),
        "listing must contain the file; stdout was:\n{stdout}"
    );
    assert!(
        stdout.contains("nested/file with spaces.txt"),
        "listing must preserve spaces in paths; stdout was:\n{stdout}"
    );
    assert!(
        !destination.exists(),
        "listing must not create a destination"
    );
    assert!(
        !log_files(scratch.path()).is_empty(),
        "listing mode must still write a log file"
    );
}

#[test]
fn rejects_an_invalid_parallel_value_without_running_rsync() {
    let scratch = ScratchDir::new("bad-parallel");
    let output = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=0"),
            OsStr::new("source"),
            OsStr::new("destination"),
        ],
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("usage: prsync"),
        "expected a usage message, got:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "prsync must not start a transfer for an invalid value"
    );
}

#[test]
fn rejects_options_that_conflict_with_chunking() {
    let scratch = ScratchDir::new("bad-options");
    for option in ["--delete", "--files-from=some-list", "--no-relative"] {
        let output = prsync(
            scratch.path(),
            [
                OsStr::new(option),
                OsStr::new("source"),
                OsStr::new("destination"),
            ],
        );
        assert_eq!(output.status.code(), Some(2), "{option} should be rejected");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("ERROR:"),
            "{option} should explain the conflict"
        );
    }
}

#[test]
fn prints_help_without_creating_a_log() {
    let scratch = ScratchDir::new("help");

    let help = prsync(scratch.path(), [OsStr::new("help")]);
    assert_success(&help, "prsync help");
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Usage:"), "help was:\n{help_text}");
    assert!(help_text.contains("--parallel"), "help was:\n{help_text}");

    let flag = prsync(scratch.path(), [OsStr::new("--help")]);
    assert_success(&flag, "prsync --help");
    assert!(
        String::from_utf8_lossy(&flag.stdout).contains("Usage:"),
        "--help must print the same help"
    );

    assert!(
        log_files(scratch.path()).is_empty(),
        "help must not create a log file"
    );
}

#[test]
fn prints_version_without_creating_a_log() {
    let scratch = ScratchDir::new("version");

    let output = prsync(scratch.path(), [OsStr::new("version")]);
    assert_success(&output, "prsync version");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(env!("CARGO_PKG_VERSION")),
        "version output must contain the crate version; got:\n{text}"
    );
    assert!(
        text.contains("prsync"),
        "version output must name the program; got:\n{text}"
    );

    let flag = prsync(scratch.path(), [OsStr::new("--version")]);
    assert_success(&flag, "prsync --version");
    assert!(
        String::from_utf8_lossy(&flag.stdout).contains(env!("CARGO_PKG_VERSION")),
        "--version must print the same version"
    );

    assert!(
        log_files(scratch.path()).is_empty(),
        "version must not create a log file"
    );
}

#[test]
fn writes_a_hidden_timestamped_log() {
    let scratch = ScratchDir::new("logfile");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");
    fs::create_dir(&source).expect("create source");
    fs::create_dir(&destination).expect("create destination");
    fs::write(source.join("alpha.txt"), b"alpha\n").expect("write alpha");

    let source_arg = source.join("");
    let destination_arg = destination.join("");
    let output = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=1"),
            OsStr::new("--archive"),
            source_arg.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&output, "prsync with logging");

    let logs = log_files(scratch.path());
    assert_eq!(logs.len(), 1, "expected exactly one log file: {logs:?}");
    let log = fs::read_to_string(&logs[0]).expect("read log file");
    assert!(log.contains("prsync "), "log was:\n{log}");
    assert!(log.contains("chunk 0"), "log was:\n{log}");
    assert!(log.contains("succeeded"), "log was:\n{log}");
}

#[test]
fn does_not_transfer_its_own_logfile() {
    let scratch = ScratchDir::new("self-log");
    let work = scratch.path().join("work");
    let destination = scratch.path().join("destination");
    fs::create_dir(&work).expect("create working directory");
    fs::create_dir(&destination).expect("create destination");
    fs::write(work.join("alpha.txt"), b"alpha\n").expect("write alpha");

    let output = Command::new(env!("CARGO_BIN_EXE_prsync"))
        .current_dir(&work)
        .arg("--parallel=1")
        .arg("--archive")
        .arg(".")
        .arg(destination.join(""))
        .output()
        .expect("run prsync from the source directory");
    assert_success(&output, "prsync from the source directory");

    assert!(
        destination.join("alpha.txt").is_file(),
        "normal files must still be transferred"
    );
    let transferred_logs: Vec<PathBuf> = fs::read_dir(&destination)
        .expect("read destination")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(".prsync-") && name.ends_with(".log"))
        })
        .collect();
    assert!(
        transferred_logs.is_empty(),
        "prsync must exclude its own log file: {transferred_logs:?}"
    );
}

#[test]
fn retries_a_transient_transfer_failure() {
    let scratch = ScratchDir::new("retry");
    let bin = scratch.path().join("bin");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");
    let counter = scratch.path().join("counter");
    fs::create_dir(&bin).expect("create fake bin");
    fs::create_dir(&source).expect("create source");
    fs::create_dir(&destination).expect("create destination");

    let fake_rsync = bin.join("rsync");
    fs::write(
        &fake_rsync,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in\n\
               *\" --dry-run \"*) printf '10 a.txt\\n' ; exit 0 ;;\n\
             esac\n\
             if [ ! -f '{counter}' ]; then\n\
               : > '{counter}'\n\
               exit 255\n\
             fi\n\
             exit 0\n",
            counter = counter.display()
        ),
    )
    .expect("write fake rsync");
    let mut permissions = fs::metadata(&fake_rsync)
        .expect("fake rsync metadata")
        .permissions();
    use std::os::unix::fs::PermissionsExt;
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_rsync, permissions).expect("make fake rsync executable");

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = Command::new(env!("CARGO_BIN_EXE_prsync"))
        .current_dir(scratch.path())
        .arg("--parallel=1")
        .arg("--retries=1")
        .arg(&source)
        .arg(&destination)
        .env("PATH", path)
        .output()
        .expect("run prsync with fake rsync");

    assert_success(&output, "retried prsync");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("retrying"),
        "the retry attempt must be reported; stderr was:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn transfers_files_whose_names_start_with_files_from_comment_markers() {
    let scratch = ScratchDir::new("comment-names");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");
    fs::create_dir(&source).expect("create source");
    fs::create_dir(&destination).expect("create destination");
    fs::write(source.join("#hash.txt"), b"hash\n").expect("write hash file");
    fs::write(source.join(";semi.txt"), b"semi\n").expect("write semi file");
    fs::write(source.join("normal.txt"), b"normal\n").expect("write normal file");

    let source_arg = source.join("");
    let destination_arg = destination.join("");
    let output = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=2"),
            OsStr::new("--archive"),
            source_arg.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&output, "prsync with comment-like filenames");
    assert_eq!(
        snapshot(&source),
        snapshot(&destination),
        "files beginning with # or ; must be transferred"
    );
}

#[test]
fn does_not_treat_an_option_value_as_help_or_version() {
    let scratch = ScratchDir::new("option-value-help");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");
    fs::create_dir(&source).expect("create source");
    fs::create_dir(&destination).expect("create destination");
    fs::write(source.join("alpha.txt"), b"alpha\n").expect("write alpha");

    let source_arg = source.join("");
    let destination_arg = destination.join("");
    let output = prsync(
        scratch.path(),
        [
            OsStr::new("--archive"),
            OsStr::new("--exclude"),
            OsStr::new("--help"),
            source_arg.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&output, "prsync with --help as an option value");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("Usage:"),
        "--help as an option value must not print prsync help"
    );
    assert!(
        destination.join("alpha.txt").is_file(),
        "the transfer must still happen"
    );
}

#[test]
fn listing_and_transfer_do_not_imply_recursion() {
    let scratch = ScratchDir::new("recursion-policy");
    let source = scratch.path().join("source");
    let destination = scratch.path().join("destination");
    let recursive_destination = scratch.path().join("recursive-destination");
    fs::create_dir_all(source.join("nested")).expect("create source tree");
    fs::create_dir(&destination).expect("create destination");
    fs::create_dir(&recursive_destination).expect("create recursive destination");
    fs::write(source.join("top.txt"), b"top\n").expect("write top");
    fs::write(source.join("nested/deep.txt"), b"deep\n").expect("write deep");

    let source_arg = source.join("");
    let list = prsync(
        scratch.path(),
        [OsStr::new("--list"), source_arg.as_os_str()],
    );
    assert_success(&list, "non-recursive prsync --list");
    assert!(
        !String::from_utf8_lossy(&list.stdout).contains("nested/deep.txt"),
        "listing must not imply recursion: {}",
        String::from_utf8_lossy(&list.stdout)
    );

    let destination_arg = destination.join("");
    let transfer = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=2"),
            source_arg.as_os_str(),
            destination_arg.as_os_str(),
        ],
    );
    assert_success(&transfer, "non-recursive transfer");
    assert!(
        !destination.join("nested/deep.txt").exists(),
        "transfer must match the non-recursive listing"
    );

    let recursive_list = prsync(
        scratch.path(),
        [
            OsStr::new("--list"),
            OsStr::new("--recursive"),
            source_arg.as_os_str(),
        ],
    );
    assert_success(&recursive_list, "recursive prsync --list");
    assert!(
        String::from_utf8_lossy(&recursive_list.stdout).contains("nested/deep.txt"),
        "an explicit --recursive listing must include nested files"
    );

    let recursive_destination_arg = recursive_destination.join("");
    let recursive_transfer = prsync(
        scratch.path(),
        [
            OsStr::new("--parallel=2"),
            OsStr::new("--recursive"),
            source_arg.as_os_str(),
            recursive_destination_arg.as_os_str(),
        ],
    );
    assert_success(&recursive_transfer, "recursive transfer");
    assert!(
        recursive_destination.join("nested/deep.txt").is_file(),
        "an explicit --recursive transfer must include nested files"
    );
}
