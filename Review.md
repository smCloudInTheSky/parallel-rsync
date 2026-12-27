# Thermos Review — Rust Reimplementation (`sm/rust-build`)

**Date:** 2026-12-27
**Scope:** Branch `sm/rust-build` (HEAD `a7aa14f` + uncommitted working-tree changes), compared against the original bash `prsync` script (`origin/main:prsync`).
**Method:** Two parallel adversarial review passes (bug/security/feature-parity + code-quality/codebase-health), synthesized and deduplicated. Top findings spot-checked in source.

**Validation performed:**
- `cargo test` → 42/42 pass (32 unit + 10 e2e; 9/10 e2e drive real rsync)
- `cargo clippy --all-targets` → zero warnings
- Findings reproduced against real `rsync 3.5.2` using `target/debug/prsync`
- Production code has zero `unwrap`/`expect`/`panic!`

**Branch note:** HEAD `a7aa14f` alone is broken — its `chunks.rs` pushes raw paths (no trailing-slash strip, so `dir/` entries make chunks recurse into other chunks' files) and `spawn_transfer` reuses the user source verbatim (no root rewrite). The uncommitted working tree fixes both via `transfer_path` and `rsync_args.rs`. This review targets the working tree.

---

## Unified verdict

**Not ship-ready as a drop-in replacement.** The core scheduling, source-root rewriting, signal cleanup (verified: exit 130/143, temp dir removed, no orphaned rsync), and exit-code mapping are sound and well-tested on the happy path. But there is one **silent data-loss bug** (C1) and one **silent no-op bug** (H1), both unacceptable in a sync tool. Fix C1 + H1, reconcile H2, tighten M1/M2 before release; add e2e coverage for files-from quoting and signal paths.

---

## Critical

### C1 — Silent data loss: filenames starting with `#` or `;` are dropped, exit 0
- **Where:** `src/main.rs:681-694` (`write_chunk`), `src/chunks.rs:56`
- **Evidence:** Paths are written raw into `--files-from` chunk files. rsync treats lines beginning with `#`/`;` as comments and skips them.
- **Repro:** source `{#hash.txt, ;semi.txt, normal.txt}` → `prsync --parallel=2 -a src/ dst/` prints `DONE`, **exit 0**, but `dst/` contains only `normal.txt`. `prsync --list src/` lists all three, so the tool actively promises files it will never move.
- **Note:** The bash original shares this flaw, but "drop-in replacement" + a lying `--list` makes it worse.
- **Fix (verified):** prefix entries whose first byte is `#`/`;` with `./` in `transfer_path`/`write_chunk` — `rsync -a --files-from` with `./#hash.txt` transfers correctly.

## High

### H1 — `--help`/`--version`/`-V` hijack the whole invocation *(flagged by both reviewers)*
- **Where:** `src/main.rs:81-91` (`early_command`)
- **Evidence:** Scans *every* argv element with `.any()`, ignoring `--` terminators and option-argument positions. Contradicts the "leading options only" contract in help text (`main.rs:107`) and README (`README.md:51`). Also inconsistent: `-h` is help only when sole arg, but `-V`/`--version` match anywhere.
- **Repro:** `prsync --exclude --help src/ dst/` → prints prsync help, **exit 0, no transfer** (`--help` was meant to be `--exclude`'s value). `prsync -a -- --version dst/` → prints version, no transfer.
- **Fix:** only honor help/version as the first token (or strictly before any positional/`--`), never inside option values. Move dispatch into `cli.rs` (see Q5).

### H2 — `--list` and the transfer pass disagree on recursion
- **Where:** `src/rsync_args.rs:226-228` + `176-178` vs `src/main.rs:230`
- **Evidence:** `--list` adds `--recursive` when the user gave no recursion flag; the transfer listing pass uses user args verbatim and adds nothing.
- **Repro:** `prsync --list src/` shows `top.txt`, `nested/`, `nested/deep.txt`; `prsync --parallel=2 src/ dst/` (no `-r`) transfers **0 files**, exit 0, `dst/` empty.
- **Fix:** apply one recursion policy to both passes.

### H3 — rsync grammar drift = silent wrong transfers *(structural root cause behind H2)*
- **Where:** `src/rsync_args.rs:282-344` (`LONG_OPTIONS_WITH_ARGUMENT`, 62 entries), comment at `:281`
- **Evidence:** Table verified complete against rsync 3.5.2 today (short set `{e,B,T,f,M,@}` exactly matches), but "Keep this in sync with `rsync --help`" has no automated drift check. When rsync adds an arg-taking option, the parser miscounts positionals → wrong `source_index` → wrong `transfer_root` → wrong files transferred, **silently**.
- **Also:** module doc (`:10-12`) claims arity-only parsing, yet `parse` encodes recursion/rsh semantics (`:92-97`, `:110-124`) and `has_no_recursion` only recognizes `no-recursive`/`no-r` (`:95`) — a leaky partial semantic model. `Invocation` stores bare indices into a slice it doesn't own, forcing every method to take the original args back (`:159`, `:184`, `:198`, `:213`) and causing the double-parse in `run()` (see Q2).
- **Fix:** `Invocation` owns its args; one parse emits a `Plan { listing_args, transfer_args, multiplex }`; add a drift test diffing the table against installed `rsync --help`.

### H4 — Orchestration trapped in the untestable binary *(both reviewers converge)*
- **Where:** `src/lib.rs:8-13` vs `src/main.rs` (842 lines)
- **Evidence:** lib exposes only leaf utilities (`chunks`, `cli`, `listing`, `logger`, `rsync_args`, `tempdir`). ~550 lines of retry/backoff, worker pool, signal handling, exit-code mapping, ssh injection, and `Outcome`/`Failure` live in `main.rs`, reachable only by spawning the binary in e2e tests. The lib doc claims it holds "the pieces worth testing in isolation" — but the pieces most worth isolating are in the bin.
- **Fix:** move `run`/transfer/process/signals/error into lib modules; `main.rs` becomes a ~100-line shell so orchestration is unit-testable with a fake rsync.

## Medium

### M1 — Temp dir world-readable; file lists leak on multi-user hosts
- **Where:** `src/tempdir.rs:38` (`fs::create_dir` → `0755` under default umask); `src/main.rs:385-388` (`File::create` → `0644` for `files.all`/`rsync-stderr`/chunks)
- **Evidence:** `stat` confirms `755` dir, `0644` files. Original `mktemp -d` is `0700`. Any local user can read the full source file list (names + sizes). The ssh control socket itself is safe (OpenSSH binds `0600`).
- **Fix:** `DirBuilderExt::mode(0o700)` for the dir, `0600` for files.

### M2 — `--remove-source-files` allowed and retried → false failures
- **Where:** `src/rsync_args.rs:249-277` (`check_long_option` rejects `--delete` but not this); `src/main.rs:643-647` (retries codes 10/12/30/35/255 by re-running the whole chunk)
- **Repro:** `prsync -a --remove-source-files src/ dst/` empties `src/`. If a chunk hits a transient error *after* moving some files, the retry re-lists already-removed sources → `link_stat … ENOENT` → exit 23, chunk reported failed even though data moved. Non-idempotent op + blind retry.
- **Fix:** reject `--remove-source-files` like `--delete`, or disable retries when present.

### M3 — GNU parallel's grouped output gone; concurrent rsyncs garble the terminal
- **Where:** `src/main.rs:703-705` (`spawn_transfer` inherits stdout/stderr for all N children)
- **Evidence:** with `--progress --stats`, stdout shows `building file list ... building file list ...` interleaved mid-line. Original ran `parallel --verbose --progress` (grouped per-job output).
- **Fix:** buffer/serialize per-chunk output, or document the regression; don't claim `--progress` "keeps working" unqualified.

### M4 — SSH multiplexing injection fragile
- **Where:** `src/main.rs:355-365` (`inject_ssh_multiplexing`)
- **Evidence:** builds `-e "ssh -o ControlMaster=auto -o ControlPath=<temp>/ssh-%C -o ControlPersist=30s"` with the path **unquoted**; rsync splits `-e` on whitespace, so a `TMPDIR` containing spaces breaks every auto-multiplexed remote transfer. `ControlPersist=30s` leaves an orphaned ssh master ~30s after exit, while `TempDir::drop` (`src/tempdir.rs:57-60`) already unlinked its socket dir.
- **Fix:** quote the ControlPath value (or guarantee a space-free socket dir); tear the master down on exit (`ControlPersist=no` / `ssh -O exit`).
- **Caveat:** code-evidenced, not reproduced against a live remote host.

### Q1 — `run()` is a 145-line god-function that parses the invocation twice
- **Where:** `src/main.rs:161-305`, esp. `:197-216`
- **Evidence:** parses `Invocation` from original args (`:197`), decides multiplexing + clones args (`:199-205`), `let mut args = args;` shadowing (`:206`), prepends self-log exclude (`:207-215`), re-parses `Invocation` (`:216`). Argv rewriting split across `main.rs` and `rsync_args.rs`. Double-parse exists only to keep indices valid after mutation — symptom of H3's index abstraction.
- **Fix:** `rsync_args` owns all rewriting and emits one `Plan`; `run()` consumes it once.

### Q2 — Dual-sink logging duplicated ~13× with drifting wording
- **Where:** `src/main.rs` — 24 console print sites vs 33 `logger.log` sites; paired events at `:289-301`, `:609-613`, `:625-629`, `:652-663`, `:232-240`, `:276-284`
- **Evidence:** wording drift already: console `"chunk {index}: {message}"` (`:609`) vs log `"chunk {index}: wait error: {message}"` (`:612`). Color constants only in `main.rs:28-31`; some events go to both sinks, some log-only (`:535-551`), some console-only (`:223-227`) — no single policy.
- **Fix:** `Logger` tees to console with level→color mapping; one call per event.

### Q3 — Three error types, two byte-identical
- **Where:** `src/cli.rs:37-61`, `src/rsync_args.rs:27-46`, `src/main.rs:817-842`
- **Evidence:** `cli::Error` and `rsync_args::Error` are equivalent `String` newtypes with identical impls (~45 duplicated lines). USAGE decoration inconsistent: embedded at construction in `cli.rs:106,119` vs appended in `main.rs:198,217`.
- **Fix:** one shared error type; decorate usage in one place.

### Q4 — `run_chunk` triplicates the retry branch; exit-code mapping duplicated
- **Where:** `src/main.rs:598-604`, `:614-620`, `:630-636` (three near-identical retry blocks, nested 4 deep); `:739-749` vs `:838-841` (signal→`128+sig` mapped twice with divergent fallbacks `unwrap_or(1)` vs `unwrap_or(130)`); `retry_delay:650` has dead defensiveness (`min(5)` then `try_from`/`unwrap_or(5)`)
- **Also:** `run() -> Result<u8, Failure>` returns `Ok(code)` for a *failed* transfer (`:302`) — `Ok` doesn't mean success.
- **Fix:** normalize spawn/wait into one `Result`, single retry loop; one exit-code mapper; explicit outcome type instead of `Ok(failure_code)`.

### Q5 — Signal subsystem: global static + unsafe + duplicated poll loops; CLI leaks
- **Where:** `src/main.rs:40` (`INTERRUPT_SIGNAL`), `:758-790` (unsafe `sigaction`), `:719-737` + `:667-679` (duplicated check-interrupt→sleep shape); `early_command`/help text in the bin (`:72-144`)
- **Evidence:** global flag makes interrupt paths untestable from lib. Polling is defensible (std has no interruptible `Child::wait`), but `signal-hook` would replace the unsafe block + static with safe registration (`libc` already a dep).
- **Fix:** extract a `signals::Interrupt` token owning flag/install/poll/sleep; `cli.rs` owns all argv interpretation including help/version dispatch and text.

### Q6 — Test health: hang risk, brittle fake, duplicated helpers, coverage gaps
- **Where:** `tests/end_to_end.rs:71-81`, `:384-391`, `:454-462` (`Command::output()` with no timeout — a retry-loop regression hangs the suite); `:415-470` (retry test sleeps real 1s `RETRY_BASE_DELAY`, matches fake-rsync args via brittle `case " $* "` spacing, fake never transfers so it passes even with C1 present); `:11-38` (`ScratchDir` reimplements the lib's pub `tempdir::TempDir`); `:83-94` vs `:398-407` (`log_files` copy-pasted inline)
- **Untested paths:** `#`/`;`/leading-space/newline names e2e; SIGINT/SIGTERM `128+sig` exit; spawn/wait-error retry; multi-chunk `Outcome.merge`/`first_code`; ssh multiplex injection; `-e` passthrough; `--` terminator e2e; `--retries=0`; N>files with real rsync; `--list`-vs-transfer recursion consistency; daemon/remote `--list`.
- **Fix:** lib-level orchestration tests with fake rsync on PATH; bound e2e runtime; reuse lib helpers.

## Low

### L1 — Odd-chunk reversal dropped (parity/perf)
`src/chunks.rs:48-57` assigns large→small to *all* chunks; the awk original buffered odd chunks and flushed small→large to stagger large-file I/O. Tie-break also differs (path ascending vs GNU `sort -rn` whole-line descending). No correctness impact. Fix: reverse odd chunks if parity is wanted.

### L2 — Literal local `~` directory source mis-rooted
`src/rsync_args.rs:396` special-cases `~` as "home" even for local paths. A real directory named `~` → `prsync -a '~' dst/` → `link_stat ".../~/~/t.txt" ENOENT`, exit 23. Fix: apply `~` expansion only to remote specs; local `~` root is `.`.

### L3 — Usage errors litter a CWD log file
`src/main.rs:59` creates the logger before `cli::parse` (`:174`). `prsync --parallel=0 a b` exits 2 but leaves `.prsync-*.log`. README only exempts help/version. Fix: parse first, or remove the log on usage error.

### L4 — "First failing exit code" is worker-order, not temporal
`src/main.rs:808-813` (`Outcome::merge`) keeps the first code in worker-spawn order. Cosmetic vs help text. Fix: record chronologically or reword.

### L5 — Newline filenames hard-fail (documented, but exit 23 not skip)
rsync `%n` escapes `\n`→`\#012` (and `\`→`\#134`), so the chunk path is wrong → `link_stat "new\#134#012line.txt"` → exit 23. README documents the limitation. Fix: detect escaped names and warn/skip, or support `--from0`.

### L6 — `sa_flags = 0` (no `SA_RESTART`)
`src/main.rs:775`: a signal can EINTR the diagnostics `fs::read` (`:413`) into a generic runtime error instead of a clean interrupt. Fix: add `SA_RESTART`.

### L7 — Missing MSRV/lints/target gates
`Cargo.toml`: edition 2024 + let-chains (`main.rs:138-139`, `logger.rs:132-133`) require Rust ≥1.88, but no `rust-version`, no `[lints]`, no unix target gate despite `libc`/`OsStrExt`/`sigaction`. Older toolchains get confusing parse errors; Windows builds fail late. Fix: `rust-version = "1.88"`, `[lints]` table, unix cfg.

### L8 — Logger carries ~100 lines of calendar math; redundant flushing
`src/logger.rs:140-217` (`UtcTime` + `civil_from_days`) reimplements UTC formatting to avoid a dep — tested and correct, but non-domain logic. `log` flushes every line (`:114`) yet also has `flush()` (`:119`) and `Drop` flush (`:130`) — `BufWriter` pointless with per-line flush. Fix: drop per-line flush, or use `time` if the zero-dep stance relaxes.

### L9 — README overclaims; scratch dir hygiene
`README.md:1` "simple drop-in replacement" contradicts the Limitations section (rejects `--delete`, `--relative`, multiple sources, newlines). `README.md:78` implies `-h` works generally; `early_command:82` restricts it to sole arg. `/html` added to `.gitignore` (local manual-test tree, never tracked, unused by tests). Fix: soften "drop-in", fix `-h` doc, remove ad-hoc scratch dir.

### L10 — Latent index panic
`src/rsync_args.rs:160` `self.positionals[0]` relies on the parse-time non-empty invariant; safe today but a bare index. Fix: `.first()` with explicit invariant message or `Option`.

---

## Feature parity vs the bash original

| Feature | Status |
|---|---|
| `--delete`/variants passthrough | **Rejected intentionally** (bash passed them through, dangerously). Documented safety tradeoff. |
| GNU parallel grouped `--progress`/`--verbose` output, job banners | **Lost** (M3) |
| Odd-chunk small→large reversal (I/O staggering) | **Lost** (L1) |
| Multiple sources | Rejected; bash was also effectively broken here (`--files-from` can't combine sources) — not a real loss |
| Hardlink groups (`-H`) across chunks | Split across chunks — shared limitation, not a regression |

**Improvements over bash (not losses):** proper error when rsync missing (bash silently exited 0), source-root rewrite, dir-slash strip, retries with backoff, ssh multiplexing, `--list`, help/version, logging, real exit codes, signal cleanup.

## Remaining uncertainty

Remote/SSH paths (M4) were reasoned about from code, not exercised against a live remote host. Everything else was reproduced locally against rsync 3.5.2.

## Suggested order of attack

1. **C1 + H1** — small, surgical fixes for the two silent-failure bugs.
2. **H2** — reconcile the recursion policy between `--list` and transfer.
3. **M1 + M2** — temp dir permissions; reject `--remove-source-files` (or disable its retries).
4. **H3 + H4** — structural work: `Plan`-based argv pipeline with drift test; invert bin/lib boundary.
5. **Q2/Q3/Q6** — logger tee, shared error type, lib-level orchestration tests + e2e coverage for quoting/signals.
