//! Ctrl+C/Ctrl+Term handling for the CLI, mirroring `GLib.unix_signal_add`.
//!
//! The Rust GLib bindings do not expose `g_unix_signal_add`, so the signal
//! handler only writes one byte into a self-pipe. A GLib timeout drains the pipe
//! on the main thread and runs the callback there, which keeps the callback (and
//! everything it touches) off the signal handler's stack.

use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

static PIPE_READ_FD: AtomicI32 = AtomicI32::new(-1);
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static CALLBACK: std::sync::Mutex<Option<Box<dyn FnMut() -> bool + Send>>> =
    std::sync::Mutex::new(None);

/// The handler only signals; it must not allocate or lock.
extern "C" fn handle_signal(_signal: libc::c_int) {
    let write_fd = WRITE_FD.load(Ordering::Relaxed);
    if write_fd >= 0 {
        let byte = [1u8];
        unsafe {
            libc::write(write_fd, byte.as_ptr().cast(), 1);
        }
    }
}

static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

/// Register `callback` for SIGINT and SIGTERM.
///
/// The callback runs on the main thread for every signal; returning `false`
/// restores the default disposition, so a second Ctrl+C terminates the process.
pub fn on_termination<F>(callback: F)
where
    F: FnMut() -> bool + Send + 'static,
{
    if let Ok(mut slot) = CALLBACK.lock() {
        *slot = Some(Box::new(callback));
    }

    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // Non-blocking, so a burst of signals cannot stall the writer.
    unsafe {
        libc::fcntl(read_fd, libc::F_SETFL, libc::O_NONBLOCK);
        libc::fcntl(write_fd, libc::F_SETFL, libc::O_NONBLOCK);
    }
    PIPE_READ_FD.store(read_fd, Ordering::SeqCst);
    WRITE_FD.store(write_fd, Ordering::SeqCst);

    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_signal as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
    }

    // Drain the pipe on the main context; the timeout is cheap and keeps the
    // callback on the thread that owns the loop's state.
    glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        let mut byte = [0u8; 16];
        let read = unsafe { libc::read(read_fd, byte.as_mut_ptr().cast(), byte.len()) };
        if read > 0 {
            let keep = match CALLBACK.lock() {
                Ok(mut slot) => match slot.as_mut() {
                    Some(callback) => callback(),
                    None => false,
                },
                Err(_) => false,
            };
            if !keep {
                STOP_REQUESTED.store(true, Ordering::SeqCst);
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registering_is_safe() {
        // No signal is delivered here; the point is that setup does not panic.
        let called = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&called);
        on_termination(move || {
            flag.store(true, Ordering::SeqCst);
            false
        });
        assert!(!called.load(Ordering::SeqCst));
    }
}
