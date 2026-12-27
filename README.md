`prsync` is a simple drop-in replacement for `rsync` for parallelising your data transfer.

Rsync is the tool of choice for copying/syncing data between locations.
It is capable of only transfering files which have changed and resuming upload/downloads.
However, the transfer speed of a single `rsync` can be somewhat slow.
This is a problem when transfering a large amount of data as it will take some time to complete.

If your rsync contains lots of files, you can benefit from transfering files in parallel.
Thus benfiting from a more effective use of your available network bandwidth and gettging the job done faster.

# Requirements

* `rsync`, available on your `PATH`. This is the **only** required transfer tool.
* An OpenSSH-compatible `ssh` client for remote `host:path` transfers.
* A Unix-like system for building and running the binary.

The original Bash script required GNU `parallel` and `awk`; `prsync` is now a
single Rust binary and needs neither. It still shells out to `rsync` for the
actual transfer — `prsync` only adds the parallel scheduling and listing.

# Build and install

```bash
cargo build --release
# Optional: put the binary on your PATH
cargo install --path .
```

The compiled binary is `target/release/prsync`.

## Prebuilt binaries

Version tags publish Linux (`x86_64`, `aarch64`) and macOS (`aarch64`,
`x86_64`) archives on the GitHub Releases page, along with a `SHA256SUMS`
file. Download the archive for your platform, verify it, and put `prsync` on
your `PATH`:

```bash
sha256sum -c SHA256SUMS --ignore-missing   # Linux
shasum -a 256 -c SHA256SUMS                # macOS
```

# Usage

If your `rsync` command looks like this:

```bash
rsync \
  --times --recursive --progress \
  --exclude "raw_reads" --exclude ".snakemake" \
  user@example.com:/my_remote_dir/ /my_local_dir/
```

Simply replace the `rsync` executable with `prsync`:

```bash
prsync \
  --times --recursive --progress \
  --exclude "raw_reads" --exclude ".snakemake" \
  user@example.com:/my_remote_dir/ /my_local_dir/
```

Every argument other than a leading `--parallel=N`, `--retries=N`, or `--list`
is passed to `rsync` verbatim, so rsync options such as `--progress` keep
working. Uploads and downloads are both supported:

```bash
# Download
prsync -av --progress user@example.com:/my_remote_dir/ /my_local_dir/

# Upload
prsync -av --progress /my_local_dir/ user@example.com:/my_remote_dir/
```

Source paths keep their normal rsync meaning. A source ending in `/` copies
the directory's contents; a source without it copies the directory itself
under its basename:

```bash
# Creates /local/html/...
prsync -av user@example.com:html /local/

# Copies the contents of html/ directly into /local/
prsync -av user@example.com:html/ /local/
```

## Help and Version

```bash
prsync help        # or: prsync --help / prsync -h
prsync version     # or: prsync --version / prsync -V
```

`help` prints the prsync-specific options, examples, logging behaviour, and
exit-status conventions. `version` prints the current prsync version, the
package description, repository, and licence. Neither command creates a log
file or invokes rsync.

## Listing Remote or Local Files

`--list` performs the dry-run listing pass and prints every entry that would
be transferred, then exits without transferring anything. It works for local
paths and for remote `host:path` sources:

```bash
prsync --list --recursive user@example.com:/my_remote_dir/
prsync --list --recursive /my_local_dir/
```

Each line is printed to stdout as `<size in bytes><TAB><path>`; informational
lines go to stderr, so the listing can be piped directly. In listing mode, the
destination argument (if any) is ignored and an empty temporary destination is
used, so the listing shows all candidate entries rather than only the entries
that differ from an existing destination.

## Number of Parallel Jobs

By default, `prsync` uses one parallel job for each available processor. If the
processor count cannot be determined, it falls back to `10` parallel jobs.
This behaviour can be overridden by using `--parallel` as a leading argument:

```bash
prsync \
  --parallel=20 \
  --times --recursive --progress \
  --exclude "raw_reads" --exclude ".snakemake" \
  user@example.com:/my_remote_dir/ /my_local_dir/
```

The value must be a positive integer. Zero, negative, and non-numeric values
are rejected with a usage message and exit code `2`, before `rsync` is run.
The effective parallelism is also clamped to the number of files/chunks, so no
empty transfer is ever started.

## Retries

Transient rsync failures are retried automatically. The default is two
retries (three attempts total) with a short increasing delay. Retries apply to
exit codes `10`, `12`, `30`, `35`, and `255` (socket, protocol, timeout, and
remote-shell failures). Use `--retries=0` to disable retries:

```bash
prsync --parallel=8 --retries=0 -av user@example.com:/data/ /backup/
```

## Logging

Every transfer and every `--list` run writes a hidden log file in the current
working directory:

```text
.prsync-YYYYMMDDTHHMMSSZ-PID-N.log
```

The file is created with mode `0600` and records:

* the argv, working directory, and effective prsync options;
* the exact listing command and its diagnostics/exit status;
* the file/byte totals and every chunk's file count and byte count;
* the chunk command template and each rsync process's exit status;
* retries, interruptions, failed chunk file lists, and the final summary.

rsync's own stdout/stderr remain attached to the terminal (so `--progress`
keeps working); prsync's decision log is separate. The current run's log file is
excluded from the transfer, so running `prsync . destination/` from a source
directory never copies the log itself. If the log file cannot be created,
prsync prints a warning and continues without logging.

`help` and `version` do not create log files.

## SSH Connection Reuse

For remote-shell transfers (`host:path`), `prsync` automatically makes all
chunk processes share one SSH connection using OpenSSH control sockets. The
listing pass establishes the connection first, then the chunks reuse it. This
avoids servers resetting or rejecting a burst of simultaneous SSH handshakes.

Connection sharing is disabled automatically when you supply `-e`/`--rsh` or
set `RSYNC_RSH`, so a custom remote shell keeps working. It is not used for
rsync daemon paths (`host::module` or `rsync://`).

# Implementation

The list of files to be transferred is calculated by first running `rsync` in
dry-run mode (`rsync --out-format="%l %n" --no-v --dry-run`).
Files are sorted by decreasing filesize and greedily assigned to the chunk with
the least data so far, which keeps chunks of approximately the same size.
Each chunk is written to a temporary file and transferred with
`rsync --files-from=<chunk file>`, at most `N` at a time. Directory entries are
written without their trailing slash, because `--files-from` treats `dir/` as
"recurse into this directory"; that would make each chunk transfer files that
belong to other chunks. The temporary directory is removed on every exit path.

The chunk command uses the directory that the dry-run paths are relative to as
its source root. This is what makes both `src` and `src/` source forms, and both
upload and download directions, work correctly with `--files-from`.

# Exit Status and Signals

Exit status is `0` when every chunk succeeds. Otherwise, `prsync` prints a
one-line summary (number of failed chunks and the first failing rsync exit
code) and exits with that rsync exit code. On `SIGINT` or `SIGTERM`, running
rsync children are terminated and temporary files are removed before `prsync`
exits with status `128 + signal`.

# Limitations

* Filenames containing **newlines** are not supported: the listing and chunk
  files are line-based. Filenames containing spaces are supported.
* Exactly one source and one destination are supported. `rsync --files-from`
  cannot combine multiple source arguments.
* `--delete` and its variants are rejected: each chunk only sees its own file
  list, so deletion would remove files belonging to other chunks.
* `prsync` manages `--files-from` and `--from0` itself; passing them through is
  rejected. `--relative`/`-R` and `--no-relative` are also rejected because
  chunk paths rely on relative path preservation with the listing root. Use
  `prsync --list` instead of rsync's `--list-only`.

# Development and CI

Run the same validation that GitHub Actions runs:

```bash
./scripts/validate.sh
```

This checks formatting, clippy (warnings denied), the test suite, a release
build, and a smoke test of the release binary. It requires `cargo`, `rustfmt`,
`clippy`, and `rsync`.

CI runs this script on every pull request and on pushes to `main`
(`.github/workflows/ci.yml`).

## Releases

Releases are built from version tags. To publish a new version:

1. Update `version` in `Cargo.toml`, then run `cargo check` so `Cargo.lock` is
   in sync.
2. Commit the version bump on `main`.
3. Tag it and push the tag: `git tag v0.2.0 && git push origin v0.2.0`.

The release workflow verifies that the tag matches `Cargo.toml`, runs
`./scripts/validate.sh`, builds archives for Linux x86_64/aarch64 and macOS
arm64/x86_64, generates `SHA256SUMS`, and publishes a GitHub Release. You can
build the same archives locally for the host target with:

```bash
./scripts/build-release.sh
# or for specific targets
./scripts/build-release.sh x86_64-unknown-linux-gnu
```

Outputs are written to `dist/`. To exercise the release workflow without
publishing a release, run it manually from the Actions tab with `dry_run`
enabled.

# Licence

MIT. See `LICENCE`.
