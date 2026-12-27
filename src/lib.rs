//! Implementation of the `prsync` binary.
//!
//! The binary is a thin entry point over [`app::run`]. The library modules
//! contain command-line parsing, rsync command planning, chunk scheduling,
//! process supervision, signal handling, logging, and temporary-directory
//! management so each can be tested without spawning the binary.

pub mod app;
pub mod chunks;
pub mod cli;
pub mod console;
pub mod failure;
pub mod listing;
pub mod logger;
pub mod rsync_args;
pub mod signals;
pub mod tempdir;
pub mod transfer;
