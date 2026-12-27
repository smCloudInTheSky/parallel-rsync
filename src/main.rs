//! `prsync`: run an rsync transfer in parallel chunks.

use std::process::ExitCode;

fn main() -> ExitCode {
    prsync::app::run(std::env::args_os().skip(1).collect())
}
