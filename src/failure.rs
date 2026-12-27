//! Fatal errors together with the process exit code they produce.

use std::io;

/// A fatal error with the exit code it should produce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Human-readable error message.
    pub message: String,
    /// Process exit code.
    pub code: u8,
}

impl Failure {
    /// Creates a failure with an explicit exit code.
    pub fn new(message: impl Into<String>, code: u8) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }

    /// Creates a runtime failure (exit code 1).
    pub fn runtime(message: impl Into<String>) -> Self {
        Self::new(message, 1)
    }

    /// Creates a usage failure (exit code 2).
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(message, 2)
    }

    /// Creates a runtime failure from an I/O error.
    pub fn io(context: &str, error: io::Error) -> Self {
        Self::runtime(format!("{context}: {error}"))
    }

    /// Creates an interruption failure (exit code 128 + signal).
    pub fn interrupted(signal: i32) -> Self {
        let code = u8::try_from(128 + signal).unwrap_or(130);
        Self::new(format!("interrupted by signal {signal}"), code)
    }
}
