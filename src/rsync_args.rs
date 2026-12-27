//! Parsing and rewriting of rsync command lines.
//!
//! `--files-from` accepts exactly one source directory and interprets every
//! entry relative to that directory. A dry-run listing, however, emits paths
//! relative to the source's parent when the source does not end in a slash.
//! Chunk invocations therefore cannot reuse the original source argument
//! verbatim: this module finds the source and replaces it with the root that
//! matches the listing.
//!
//! The module does not interpret most rsync options. It tracks option arity
//! so that the positional source and destination can be found reliably, and
//! tracks the remote-shell option because SSH multiplexing depends on it.
//! [`Plan::build`] parses once and produces every command line the run needs.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

/// Whether `prsync` is going to transfer or only list entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A normal transfer: one source and one destination are required.
    Transfer,
    /// A listing pass: a destination is optional and ignored.
    List,
}

/// A malformed or unsupported rsync command line.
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
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Options that affect the command lines produced by [`Plan::build`].
#[derive(Debug, Default)]
pub struct PlanOptions<'a> {
    /// Exclude this filename from both listing and transfer invocations.
    pub log_file: Option<&'a OsStr>,
    /// When set, eligible remote-shell invocations share this ssh ControlPath.
    pub ssh_control_path: Option<&'a Path>,
}

/// Every rsync command line needed for one `prsync` run.
///
/// The arguments are parsed once. Rewrites such as the log self-exclusion and
/// SSH multiplexing are applied while preserving the source/destination
/// positions, so callers never need to re-parse the rewritten arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    invocation: Invocation,
    multiplexed: bool,
}

impl Plan {
    /// Parses `args` and builds the listing and transfer command lines.
    ///
    /// # Errors
    ///
    /// Returns an error when the arguments are malformed or use an option that
    /// conflicts with chunked transfers.
    pub fn build(args: Vec<OsString>, mode: Mode, options: PlanOptions<'_>) -> Result<Self, Error> {
        let mut invocation = Invocation::parse(args, mode)?;
        let multiplexed = options.ssh_control_path.is_some()
            && !invocation.has_rsh()
            && invocation.is_remote_shell();

        let mut prefix = Vec::new();
        if let Some(log_file) = options.log_file {
            let mut exclude = OsString::from("--exclude=");
            exclude.push(log_file);
            prefix.push(exclude);
        }
        if multiplexed && let Some(control_path) = options.ssh_control_path {
            let mut command = OsString::from("ssh -o ControlMaster=auto -o ControlPath=");
            command.push(control_path.as_os_str());
            command.push(" -o ControlPersist=30s");
            prefix.push(OsString::from("-e"));
            prefix.push(command);
        }
        invocation.prepend(prefix);

        Ok(Self {
            invocation,
            multiplexed,
        })
    }

    /// The parsed invocation, including injected options.
    pub fn invocation(&self) -> &Invocation {
        &self.invocation
    }

    /// The final base arguments, used by the transfer listing pass.
    pub fn args(&self) -> &[OsString] {
        self.invocation.args()
    }

    /// Whether an SSH ControlMaster option was injected.
    pub fn is_multiplexed(&self) -> bool {
        self.multiplexed
    }

    /// Arguments for a chunk transfer, with the source rewritten.
    pub fn transfer_args(&self) -> Vec<OsString> {
        self.invocation.transfer_args()
    }

    /// Arguments for a `--list` pass using a fresh destination.
    pub fn listing_only_args(&self, destination: &OsStr) -> Vec<OsString> {
        self.invocation.listing_only_args(destination)
    }
}

/// The source/destination position of an rsync command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    args: Vec<OsString>,
    source_index: usize,
    destination_index: Option<usize>,
    has_rsh: bool,
}

impl Invocation {
    /// Parses `args` and locates the source and destination.
    ///
    /// # Errors
    ///
    /// Returns an error when the source is missing, when multiple sources are
    /// given (`--files-from` cannot combine them), or when an option that
    /// conflicts with chunked transfers is present.
    pub fn parse(args: Vec<OsString>, mode: Mode) -> Result<Self, Error> {
        let mut positionals = Vec::new();
        let mut has_rsh = false;
        let mut end_of_options = false;
        let mut index = 0;

        while index < args.len() {
            let token = args[index].as_encoded_bytes();

            if end_of_options || token == b"-" || !token.starts_with(b"-") {
                positionals.push(index);
                index += 1;
                continue;
            }

            if token == b"--" {
                end_of_options = true;
                index += 1;
                continue;
            }

            if let Some(long) = token.strip_prefix(b"--") {
                let (name, has_value) = split_long_option(long);
                check_long_option(name)?;

                if name == b"rsh" {
                    has_rsh = true;
                }

                index += if !has_value && long_option_takes_argument(name) {
                    2
                } else {
                    1
                };
                continue;
            }

            let mut short_index = 1;
            while short_index < token.len() {
                let option = token[short_index];
                match option {
                    b'e' => has_rsh = true,
                    b'R' => {
                        return Err(Error::new(
                            "--relative/--no-relative conflicts with prsync's chunked transfers",
                        ));
                    }
                    b'0' => {
                        return Err(Error::new(
                            "--from0 conflicts with prsync's line-based chunk files",
                        ));
                    }
                    _ => {}
                }

                if short_option_takes_argument(option) {
                    if short_index + 1 == token.len() {
                        index += 1;
                    }
                    break;
                }
                short_index += 1;
            }
            index += 1;
        }

        let Some(source_index) = positionals.first().copied() else {
            return Err(Error::new("missing rsync source argument"));
        };
        if positionals.len() > 2 {
            return Err(Error::new(
                "prsync supports exactly one rsync source and one destination \
                 (rsync --files-from cannot combine multiple sources)",
            ));
        }
        let destination_index = positionals.get(1).copied();
        if mode == Mode::Transfer && destination_index.is_none() {
            return Err(Error::new("missing rsync destination argument"));
        }

        Ok(Self {
            args,
            source_index,
            destination_index,
            has_rsh,
        })
    }

    /// The arguments owned by this invocation.
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// The source argument.
    pub fn source(&self) -> &OsStr {
        self.args[self.source_index].as_os_str()
    }

    /// The destination argument, if one was supplied.
    pub fn destination(&self) -> Option<&OsStr> {
        self.destination_index
            .map(|index| self.args[index].as_os_str())
    }

    /// Index of the source argument in [`Self::args`].
    pub fn source_index(&self) -> usize {
        self.source_index
    }

    /// Index of the destination argument, if one was supplied.
    pub fn destination_index(&self) -> Option<usize> {
        self.destination_index
    }

    /// Whether the user supplied `-e` or `--rsh`.
    pub fn has_rsh(&self) -> bool {
        self.has_rsh
    }

    /// Whether either endpoint uses a remote shell (`host:path`).
    ///
    /// Daemon endpoints (`host::module` and `rsync://`) are not remote-shell
    /// endpoints and do not use `ssh`.
    pub fn is_remote_shell(&self) -> bool {
        is_remote_shell_spec(self.source()) || self.destination().is_some_and(is_remote_shell_spec)
    }

    /// Returns the arguments for a chunk transfer.
    ///
    /// The source is replaced by the directory that the listing paths are
    /// relative to, and recursion is disabled because every entry is already
    /// listed explicitly. Listed directory entries are created without
    /// recursing into them, which prevents chunks from transferring each
    /// other's files.
    pub fn transfer_args(&self) -> Vec<OsString> {
        let mut out = self.args.clone();
        out[self.source_index] = transfer_root(&self.args[self.source_index]);
        insert_option(&mut out, OsString::from("--no-r"));
        out
    }

    /// Builds the arguments for a listing-only pass.
    ///
    /// The supplied destination argument, if any, is discarded and replaced by
    /// `destination` so the dry run lists every entry rather than only the
    /// entries that differ from the user's destination. Recursion is left
    /// exactly as the user supplied it, matching the transfer pass.
    pub fn listing_only_args(&self, destination: &OsStr) -> Vec<OsString> {
        let mut out = Vec::with_capacity(self.args.len() + 1);
        for (index, arg) in self.args.iter().enumerate() {
            if Some(index) == self.destination_index {
                continue;
            }
            out.push(arg.clone());
        }

        out.push(destination.to_owned());
        out
    }

    /// Prepends options while keeping positional indices valid.
    fn prepend(&mut self, prefix: Vec<OsString>) {
        if prefix.is_empty() {
            return;
        }
        let offset = prefix.len();
        self.source_index += offset;
        if let Some(index) = &mut self.destination_index {
            *index += offset;
        }
        self.args.splice(0..0, prefix);
    }
}

/// Inserts an option before a `--` terminator, or appends it.
fn insert_option(args: &mut Vec<OsString>, option: OsString) {
    if let Some(index) = args.iter().position(|arg| arg.as_encoded_bytes() == b"--") {
        args.insert(index, option);
    } else {
        args.push(option);
    }
}

fn split_long_option(option: &[u8]) -> (&[u8], bool) {
    match option.iter().position(|&byte| byte == b'=') {
        Some(index) => (&option[..index], true),
        None => (option, false),
    }
}

fn check_long_option(name: &[u8]) -> Result<(), Error> {
    if name == b"files-from" {
        return Err(Error::new(
            "prsync manages --files-from; remove it from the rsync arguments",
        ));
    }
    if name == b"from0" {
        return Err(Error::new(
            "--from0 conflicts with prsync's line-based chunk files",
        ));
    }
    if name == b"list-only" {
        return Err(Error::new(
            "use `prsync --list` instead of rsync's --list-only",
        ));
    }
    if name == b"no-relative" || name == b"relative" {
        return Err(Error::new(
            "--relative/--no-relative conflicts with prsync's chunked transfers",
        ));
    }
    if name == b"del" || name.starts_with(b"delete") {
        return Err(Error::new(
            "--delete conflicts with chunked transfers and can remove files \
             outside the current chunk",
        ));
    }
    Ok(())
}

/// Options that consume the following argument when no `=` value is present.
///
/// Keep this in sync with the "Options" section of `rsync --help`.
const LONG_OPTIONS_WITH_ARGUMENT: &[&str] = &[
    "address",
    "backup-dir",
    "block-size",
    "bwlimit",
    "cc",
    "checksum-choice",
    "checksum-seed",
    "chmod",
    "chown",
    "compare-dest",
    "compress-choice",
    "compress-level",
    "compress-threads",
    "confine-root",
    "contimeout",
    "copy-as",
    "copy-dest",
    "debug",
    "early-input",
    "exclude",
    "exclude-from",
    "files-from",
    "filter",
    "groupmap",
    "iconv",
    "include",
    "include-from",
    "info",
    "link-dest",
    "log-file",
    "log-file-format",
    "max-alloc",
    "max-delete",
    "max-size",
    "min-size",
    "modify-window",
    "nice",
    "only-write-batch",
    "out-format",
    "outbuf",
    "partial-dir",
    "password-file",
    "port",
    "protocol",
    "read-batch",
    "remote-option",
    "rsh",
    "rsync-path",
    "skip-compress",
    "sockopts",
    "stderr",
    "stop-after",
    "stop-at",
    "suffix",
    "temp-dir",
    "timeout",
    "usermap",
    "write-batch",
    "zc",
    "zl",
    "zt",
];

fn long_option_takes_argument(name: &[u8]) -> bool {
    std::str::from_utf8(name).is_ok_and(|name| LONG_OPTIONS_WITH_ARGUMENT.contains(&name))
}

/// Short options that consume the rest of the cluster or the next argument.
fn short_option_takes_argument(option: u8) -> bool {
    matches!(option, b'e' | b'B' | b'T' | b'f' | b'M' | b'@')
}

/// Returns the directory that dry-run listing paths are relative to.
///
/// A source ending in `/` (or naming `.`, `..`, `~`, or an empty remote path)
/// lists its contents; every other source is listed under its own basename,
/// so its parent directory is the root that `--files-from` needs.
fn transfer_root(source: &OsStr) -> OsString {
    let bytes = source.as_encoded_bytes();

    if bytes.starts_with(b"rsync://") {
        return OsString::from_vec(daemon_root(bytes));
    }
    if let Some(separator) = daemon_separator(bytes) {
        return OsString::from_vec(daemon_root_with_separator(bytes, separator));
    }
    if let Some(colon) = remote_shell_separator(bytes) {
        let (prefix, path) = bytes.split_at(colon + 1);
        let mut root = prefix.to_vec();
        root.extend_from_slice(&path_root(path));
        return OsString::from_vec(root);
    }

    OsString::from_vec(path_root(bytes))
}

fn path_root(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        return b".".to_vec();
    }
    if path == b"/" {
        return b"/".to_vec();
    }
    if path.ends_with(b"/") {
        let trimmed = trim_trailing_slashes(path);
        return if trimmed.is_empty() {
            b"/".to_vec()
        } else {
            trimmed.to_vec()
        };
    }

    let last_component = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
    if matches!(last_component, b"." | b".." | b"~") {
        return path.to_vec();
    }

    match path.iter().rposition(|&byte| byte == b'/') {
        Some(0) => b"/".to_vec(),
        Some(index) => path[..index].to_vec(),
        None => b".".to_vec(),
    }
}

fn daemon_root(bytes: &[u8]) -> Vec<u8> {
    if bytes.ends_with(b"/") {
        return path_root(bytes);
    }
    let trimmed = bytes;
    let Some(scheme) = trimmed.windows(3).position(|window| window == b"://") else {
        return trimmed.to_vec();
    };
    let authority_start = scheme + 3;
    let Some(slash) = trimmed[authority_start..]
        .iter()
        .position(|&byte| byte == b'/')
    else {
        return trimmed.to_vec();
    };
    let path_start = authority_start + slash + 1;

    if path_start >= trimmed.len() || !trimmed[path_start..].contains(&b'/') {
        return trimmed.to_vec();
    }

    match trimmed.iter().rposition(|&byte| byte == b'/') {
        Some(index) if index >= path_start => trimmed[..index].to_vec(),
        _ => trimmed.to_vec(),
    }
}

fn daemon_root_with_separator(bytes: &[u8], separator: usize) -> Vec<u8> {
    if bytes.ends_with(b"/") {
        return path_root(bytes);
    }
    let trimmed = bytes;
    let path_start = separator + 2;
    if path_start >= trimmed.len() || !trimmed[path_start..].contains(&b'/') {
        return trimmed.to_vec();
    }

    match trimmed.iter().rposition(|&byte| byte == b'/') {
        Some(index) if index >= path_start => trimmed[..index].to_vec(),
        _ => trimmed.to_vec(),
    }
}

fn trim_trailing_slashes(path: &[u8]) -> &[u8] {
    let end = path
        .iter()
        .rposition(|&byte| byte != b'/')
        .map_or(0, |index| index + 1);
    &path[..end]
}

/// Returns the colon of a `host:path` source, if the source uses a remote shell.
fn remote_shell_separator(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(b"rsync://") {
        return None;
    }
    let colon = bytes.iter().position(|&byte| byte == b':')?;
    if bytes.get(colon + 1) == Some(&b':') {
        return None;
    }
    let slash = bytes.iter().position(|&byte| byte == b'/');
    if slash.is_some_and(|slash| slash < colon) {
        return None;
    }
    Some(colon)
}

/// Returns the first colon of a `host::module` source, if it is a daemon path.
fn daemon_separator(bytes: &[u8]) -> Option<usize> {
    let separator = bytes.windows(2).position(|window| window == b"::")?;
    let slash = bytes.iter().position(|&byte| byte == b'/');
    if slash.is_some_and(|slash| slash < separator) {
        return None;
    }
    Some(separator)
}

fn is_remote_shell_spec(spec: &OsStr) -> bool {
    let bytes = spec.as_encoded_bytes();
    !bytes.starts_with(b"rsync://")
        && daemon_separator(bytes).is_none()
        && remote_shell_separator(bytes).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_strings(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn finds_positionals_past_option_arguments() {
        let args = os_strings(&[
            "-av",
            "--exclude",
            "raw_reads",
            "-e",
            "ssh -p 22",
            "host:html",
            ".",
        ]);
        let invocation = Invocation::parse(args, Mode::Transfer).expect("valid");
        assert_eq!(invocation.source_index(), 5);
        assert_eq!(invocation.destination_index(), Some(6));
        assert!(invocation.has_rsh());
    }

    #[test]
    fn handles_attached_option_values() {
        let args = os_strings(&["--exclude=raw", "-essh", "-B1024", "src", "dst"]);
        let invocation = Invocation::parse(args, Mode::Transfer).expect("valid");
        assert_eq!(invocation.source_index(), 3);
        assert_eq!(invocation.destination_index(), Some(4));
        assert!(invocation.has_rsh());
    }

    #[test]
    fn rejects_multiple_sources() {
        let args = os_strings(&["a", "b", "dest"]);
        assert!(Invocation::parse(args, Mode::Transfer).is_err());
    }

    #[test]
    fn rejects_managed_or_dangerous_options() {
        for args in [
            &["--files-from=list", "src", "dst"][..],
            &["--from0", "src", "dst"],
            &["-0", "src", "dst"],
            &["--delete", "src", "dst"],
            &["--delete-after", "src", "dst"],
            &["--no-relative", "src", "dst"],
            &["--relative", "src", "dst"],
            &["-R", "src", "dst"],
        ] {
            assert!(
                Invocation::parse(os_strings(args), Mode::Transfer).is_err(),
                "expected {args:?} to be rejected"
            );
        }
    }

    #[test]
    fn replaces_the_source_and_disables_recursion() {
        let args = os_strings(&["-r", "host:html", "."]);
        let invocation = Invocation::parse(args, Mode::Transfer).expect("valid");
        let transfer = invocation.transfer_args();
        assert_eq!(transfer, os_strings(&["-r", "host:.", ".", "--no-r"]));
    }

    #[test]
    fn inserts_options_before_a_terminator() {
        let args = os_strings(&["-r", "--", "host:html", "."]);
        let invocation = Invocation::parse(args, Mode::Transfer).expect("valid");
        let transfer = invocation.transfer_args();
        assert_eq!(transfer, os_strings(&["-r", "--no-r", "--", "host:.", "."]));
    }

    #[test]
    fn builds_listing_arguments_without_the_user_destination() {
        let args = os_strings(&["-v", "host:html", "dst"]);
        let invocation = Invocation::parse(args, Mode::List).expect("valid");
        let listing = invocation.listing_only_args(OsStr::new("/tmp/empty"));
        assert_eq!(
            listing,
            os_strings(&["-v", "host:html", "/tmp/empty"]),
            "listing must not add recursion when the user did not ask for it"
        );
    }

    #[test]
    fn preserves_an_explicit_recursion_choice() {
        let args = os_strings(&["-r", "src", "dst"]);
        let invocation = Invocation::parse(args, Mode::List).expect("valid");
        let listing = invocation.listing_only_args(OsStr::new("/tmp/empty"));
        assert_eq!(listing, os_strings(&["-r", "src", "/tmp/empty"]));
    }

    #[test]
    fn computes_local_roots() {
        let cases = [
            ("src/html", "src"),
            ("src/html/", "src/html"),
            ("src/html//", "src/html"),
            ("html", "."),
            ("file.txt", "."),
            ("/a/b", "/a"),
            ("/a/b/", "/a/b"),
            ("/a", "/"),
            ("/", "/"),
            (".", "."),
            ("./", "."),
            ("..", ".."),
            ("../", ".."),
            ("./html", "."),
        ];
        for (source, expected) in cases {
            assert_eq!(
                transfer_root(OsStr::new(source)),
                OsString::from(expected),
                "source {source}"
            );
        }
    }

    #[test]
    fn computes_remote_roots() {
        let cases = [
            ("host:html", "host:."),
            ("host:html/", "host:html"),
            ("host:/a/b", "host:/a"),
            ("host:/a/b/", "host:/a/b"),
            ("host:/", "host:/"),
            ("host:~/html", "host:~"),
            ("host:~/html/", "host:~/html"),
            ("host:..", "host:.."),
            ("user@host:dir/file", "user@host:dir"),
        ];
        for (source, expected) in cases {
            assert_eq!(
                transfer_root(OsStr::new(source)),
                OsString::from(expected),
                "source {source}"
            );
        }
    }

    #[test]
    fn computes_daemon_roots() {
        let cases = [
            ("host::module/dir", "host::module"),
            ("host::module/dir/", "host::module/dir"),
            ("host::module", "host::module"),
            ("host::module/", "host::module"),
            ("rsync://host/module/dir", "rsync://host/module"),
            ("rsync://host/module/dir/", "rsync://host/module/dir"),
            ("rsync://host/module", "rsync://host/module"),
            ("rsync://host/module/", "rsync://host/module"),
        ];
        for (source, expected) in cases {
            assert_eq!(
                transfer_root(OsStr::new(source)),
                OsString::from(expected),
                "source {source}"
            );
        }
    }

    #[test]
    fn distinguishes_remote_shell_from_daemon_endpoints() {
        assert!(is_remote_shell_spec(OsStr::new("host:path")));
        assert!(is_remote_shell_spec(OsStr::new("user@host:path")));
        assert!(!is_remote_shell_spec(OsStr::new("host::module")));
        assert!(!is_remote_shell_spec(OsStr::new("rsync://host/module")));
        assert!(!is_remote_shell_spec(OsStr::new("/local/path")));
        assert!(!is_remote_shell_spec(OsStr::new("local/file:with/colon")));
        assert!(is_remote_shell_spec(OsStr::new("local:looks/remote")));
    }

    #[test]
    fn plan_injects_log_exclusion_and_ssh_multiplexing_while_keeping_indices_valid() {
        let args = os_strings(&["-r", "host:html", "."]);
        let control_path = Path::new("/tmp/ssh-%C");
        let plan = Plan::build(
            args,
            Mode::Transfer,
            PlanOptions {
                log_file: Some(OsStr::new(".prsync-test.log")),
                ssh_control_path: Some(control_path),
            },
        )
        .expect("valid plan");

        assert!(plan.is_multiplexed());
        assert_eq!(
            plan.args(),
            os_strings(&[
                "--exclude=.prsync-test.log",
                "-e",
                "ssh -o ControlMaster=auto -o ControlPath=/tmp/ssh-%C -o ControlPersist=30s",
                "-r",
                "host:html",
                ".",
            ])
        );
        assert_eq!(plan.invocation().source(), OsStr::new("host:html"));
        assert_eq!(plan.invocation().destination(), Some(OsStr::new(".")));
        assert_eq!(
            plan.transfer_args(),
            os_strings(&[
                "--exclude=.prsync-test.log",
                "-e",
                "ssh -o ControlMaster=auto -o ControlPath=/tmp/ssh-%C -o ControlPersist=30s",
                "-r",
                "host:.",
                ".",
                "--no-r",
            ])
        );
    }

    #[test]
    fn plan_respects_an_explicit_remote_shell() {
        let args = os_strings(&["-e", "ssh -p 22", "host:html", "."]);
        let plan = Plan::build(
            args,
            Mode::Transfer,
            PlanOptions {
                log_file: None,
                ssh_control_path: Some(Path::new("/tmp/ssh-%C")),
            },
        )
        .expect("valid plan");

        assert!(!plan.is_multiplexed());
        assert_eq!(
            plan.args(),
            os_strings(&["-e", "ssh -p 22", "host:html", "."])
        );
    }

    #[test]
    fn plan_does_not_multiplex_local_or_daemon_endpoints() {
        for args in [
            &["-r", "src", "dst"][..],
            &["--archive", "host::module", "dst"],
            &["--archive", "rsync://host/module", "dst"],
        ] {
            let plan = Plan::build(
                os_strings(args),
                Mode::Transfer,
                PlanOptions {
                    log_file: None,
                    ssh_control_path: Some(Path::new("/tmp/ssh-%C")),
                },
            )
            .expect("valid plan");
            assert!(!plan.is_multiplexed(), "args were {args:?}");
        }
    }

    #[test]
    fn covers_every_argument_taking_option_in_installed_rsync() {
        let Ok(output) = std::process::Command::new("rsync").arg("--help").output() else {
            return;
        };
        if !output.status.success() {
            return;
        }

        let help = String::from_utf8_lossy(&output.stdout);
        let mut missing = Vec::new();
        for line in help.lines() {
            let Some(rest) = line.trim_start().strip_prefix("--") else {
                continue;
            };
            let end = rest.find(['=', ',', ' ']).unwrap_or(rest.len());
            let name = &rest[..end];
            if rest[end..].starts_with('=') && !LONG_OPTIONS_WITH_ARGUMENT.contains(&name) {
                missing.push(name.to_owned());
            }
        }

        assert!(
            missing.is_empty(),
            "LONG_OPTIONS_WITH_ARGUMENT is missing rsync options with arguments: {missing:?}"
        );
    }
}
