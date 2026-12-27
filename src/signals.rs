//! SIGINT/SIGTERM tracking and interrupt-aware sleeping.

use std::io;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

/// How often child processes and the interrupt flag are polled.
pub const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Non-zero after SIGINT or SIGTERM has been received.
static INTERRUPT_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// Returns the interrupting signal, if one has been received.
pub fn interrupted() -> Option<i32> {
    match INTERRUPT_SIGNAL.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}

extern "C" fn record_signal(signal: libc::c_int) {
    // Only an atomic store happens here, which is async-signal-safe.
    INTERRUPT_SIGNAL.store(signal, Ordering::SeqCst);
}

/// Installs handlers for SIGINT and SIGTERM.
///
/// # Errors
///
/// Returns the operating-system error if the signal mask or a handler cannot
/// be installed.
pub fn install() -> io::Result<()> {
    // SAFETY: `action` is fully initialised before use, `record_signal` only
    // performs an atomic store, and the syscall result is checked.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = record_signal as *const () as libc::sighandler_t;
        if libc::sigemptyset(&mut action.sa_mask) != 0 {
            return Err(io::Error::last_os_error());
        }
        action.sa_flags = 0;

        for signal in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }

    Ok(())
}

/// Sleeps for `duration` unless an interrupt arrives first.
///
/// Returns `true` when the full duration elapsed, or `false` on interrupt.
pub fn sleep_unless_interrupted(duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if interrupted().is_some() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep((deadline - now).min(POLL_INTERVAL));
    }
}
