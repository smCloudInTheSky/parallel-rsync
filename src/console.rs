//! ANSI color prefixes for console messages.

/// Red error text.
pub const RED: &str = "\x1b[0;31m";
/// Orange warning text.
pub const ORANGE: &str = "\x1b[0;33m";
/// Green informational text.
pub const GREEN: &str = "\x1b[0;32m";
/// Reset console color.
pub const RESET: &str = "\x1b[0m";
