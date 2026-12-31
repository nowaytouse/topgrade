use std::time::{Duration, Instant};

mod interrupted;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use self::unix::set_handler;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::set_handler;

pub use self::interrupted::*;

/// Check a command boundary without consuming the signal. The outer
/// runner owns acknowledgement and decides whether to print a summary.
pub fn check() -> std::io::Result<()> {
    if interrupted() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "Update interrupted",
        ));
    }
    Ok(())
}

/// Wake promptly on Ctrl+C. Callers check again immediately before dispatch.
pub fn backoff(delay: Duration) {
    let start = Instant::now();
    while !interrupted() {
        let left = delay.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}
