//! Warnings the engine reports without failing the operation.
//!
//! The engine never prints. A caller runs a job inside [`scope`] with a
//! handler that receives each [`Warning`] and reports it its own way.
//! Without a handler, warnings are dropped. Like cancellation, the handler
//! belongs to the thread that runs the job, so concurrent jobs never see
//! each other's warnings.
//!
//! # Example
//!
//! ```
//! use std::cell::RefCell;
//! use std::rc::Rc;
//! use xc_core::diagnostics::{self, Warning};
//!
//! let seen = Rc::new(RefCell::new(Vec::new()));
//! let sink = seen.clone();
//! diagnostics::scope(
//!     move |warning: &Warning| sink.borrow_mut().push(format!("{warning:?}")),
//!     || {
//!         // Run engine work here; its warnings reach the handler.
//!     },
//! );
//! assert!(seen.borrow().is_empty());
//! ```

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// A condition worth reporting that does not stop the operation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "warning", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Warning {
    /// A walk found the archive being written among its inputs and left it out.
    ArchiveContainsItself {
        /// The archive, as the walk found it.
        path: PathBuf,
    },
    /// A walk did not descend into a directory on another filesystem.
    OtherFilesystem {
        /// The directory not entered.
        path: PathBuf,
    },
    /// Reading a file's SELinux context failed. `call` names the operation
    /// as GNU tar reports it, such as `lgetfileconat`.
    SelinuxRead {
        /// The file.
        path: PathBuf,
        /// The call that failed.
        #[serde(deserialize_with = "crate::interned::deserialize")]
        call: crate::interned::Name,
        /// The operating system's message.
        reason: String,
    },
    /// Restoring a file's SELinux context failed. `call` names the operation
    /// as GNU tar reports it, such as `setfileconat`.
    SelinuxWrite {
        /// The file.
        path: PathBuf,
        /// The call that failed.
        #[serde(deserialize_with = "crate::interned::deserialize")]
        call: crate::interned::Name,
        /// The operating system's message.
        reason: String,
    },
}

type Handler = Rc<dyn Fn(&Warning)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Run `f` with `handler` receiving the engine's warnings on this thread.
/// Scopes nest; the previous handler is restored when `f` returns or
/// unwinds. Work on other threads, and work outside any scope, is not
/// affected.
pub fn scope<T>(handler: impl Fn(&Warning) + 'static, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Handler>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            HANDLER.with(|current| *current.borrow_mut() = previous);
        }
    }
    let handler: Handler = Rc::new(handler);
    let previous = HANDLER.with(|current| current.borrow_mut().replace(handler));
    let _restore = Restore(previous);
    f()
}

/// Report `warning` to this thread's handler, if any.
pub fn warn(warning: Warning) {
    // Release the borrow before calling, so a handler may itself do engine work.
    if let Some(handler) = HANDLER.with(|current| current.borrow().clone()) {
        handler(&warning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::PathBuf;

    #[test]
    fn warnings_reach_only_the_innermost_scope_on_this_thread() {
        let outer = Rc::new(Cell::new(0));
        let inner = Rc::new(Cell::new(0));
        let warning = || Warning::OtherFilesystem {
            path: PathBuf::from("mnt"),
        };
        warn(warning());
        scope(
            {
                let outer = outer.clone();
                move |_: &Warning| outer.set(outer.get() + 1)
            },
            || {
                scope(
                    {
                        let inner = inner.clone();
                        move |_: &Warning| inner.set(inner.get() + 1)
                    },
                    || warn(warning()),
                );
                warn(warning());
                std::thread::spawn(move || warn(warning())).join().unwrap();
            },
        );
        warn(warning());
        assert_eq!((outer.get(), inner.get()), (1, 1));
    }
}
