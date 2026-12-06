//! Per-job cancellation.
//!
//! A [`CancelToken`] belongs to one job. The engine checks the token of the
//! job running on the current thread between bounded units of work: buffer
//! copies, archive entries, codec blocks, directory entries and helper
//! process polls. A cancelled operation fails with [`Cancelled`], which
//! [`is_cancelled`] recognizes, so a caller can report it as a cancellation
//! rather than a failure.
//!
//! Engine work runs on the thread that called it. [`scope`] makes a token
//! current for the duration of a call; work started outside any scope can
//! never be cancelled. Cancelling one token never affects work that runs
//! under another.
//!
//! # Example
//!
//! ```
//! use xc_core::cancel::{self, CancelToken};
//!
//! let token = CancelToken::new();
//! let worker = token.clone();
//! let done = std::thread::spawn(move || {
//!     cancel::scope(&worker, || loop {
//!         // Engine work checks the current token as it goes.
//!         if let Err(error) = cancel::check() {
//!             return error;
//!         }
//!         std::thread::yield_now();
//!     })
//! });
//! token.cancel();
//! let error = done.join().unwrap();
//! assert!(cancel::is_cancelled(&error.into()));
//! ```

use std::cell::RefCell;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A shared cancellation flag for one job. Clones refer to the same flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the job to stop at its next check. This only performs a
    /// lock-free atomic store, so a signal handler may call it.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether [`CancelToken::cancel`] was called on this token or a clone.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

thread_local! {
    static CURRENT: RefCell<Option<CancelToken>> = const { RefCell::new(None) };
}

/// Run `f` with `token` as the current thread's cancellation token. Scopes
/// nest; the previous token is restored when `f` returns or unwinds.
pub fn scope<T>(token: &CancelToken, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<CancelToken>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            CURRENT.with(|current| *current.borrow_mut() = previous);
        }
    }
    let previous = CURRENT.with(|current| current.borrow_mut().replace(token.clone()));
    let _restore = Restore(previous);
    f()
}

/// The token of the job running on this thread, if any.
pub fn current() -> Option<CancelToken> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Fail with [`Cancelled`] if the current job was cancelled.
pub fn check() -> io::Result<()> {
    let cancelled = CURRENT.with(|current| {
        current
            .borrow()
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
    });
    if cancelled {
        // Not ErrorKind::Interrupted: std::io retries those.
        Err(io::Error::other(Cancelled))
    } else {
        Ok(())
    }
}

/// The error an operation returns when its job was cancelled.
#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Cancelled {}

/// Whether `error` reports a cancellation. The marker can sit directly in
/// the chain, inside an engine [`Error`](crate::Error), or inside an
/// `io::Error` passed along by a codec or libarchive.
pub fn is_cancelled(error: &anyhow::Error) -> bool {
    crate::error::causes(error).any(|cause| cause.is::<Cancelled>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_per_scope_and_restored() {
        let outer = CancelToken::new();
        let inner = CancelToken::new();
        assert!(check().is_ok());
        scope(&outer, || {
            scope(&inner, || {
                inner.cancel();
                assert!(check().is_err());
            });
            assert!(check().is_ok());
            outer.cancel();
            let error = anyhow::Error::from(check().unwrap_err());
            assert!(is_cancelled(&error));
            assert_eq!(error.to_string(), "interrupted");
        });
        assert!(check().is_ok());
    }

    #[test]
    fn cancelling_one_thread_leaves_another_running() {
        let first = CancelToken::new();
        let second = CancelToken::new();
        first.cancel();
        let other = std::thread::spawn({
            let second = second.clone();
            move || scope(&second, check)
        });
        assert!(scope(&first, check).is_err());
        assert!(other.join().unwrap().is_ok());
    }
}
