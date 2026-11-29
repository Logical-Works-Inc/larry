//! The listing `/mcp` asked for (larry#685), run off the frame's loop so keys are answered
//! while a server uses its bound. Dropping it ends every server it started.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::executor::mcp_probe::listing;
use crate::executor::process_env;

/// One listing under way.
pub(super) struct Listing {
    /// Set to end the conversations with the servers.
    cancel: Arc<AtomicBool>,
    /// The thread that asks them, until its rows are taken.
    thread: Option<JoinHandle<Vec<String>>>,
}

impl Listing {
    /// Starts asking the stored servers for their tools.
    pub(super) fn start() -> std::io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name(String::from("mcp-listing"))
            .spawn(move || rows(&cancelled))?;
        Ok(Self {
            cancel,
            thread: Some(thread),
        })
    }

    /// The rows, once every server has answered or been found down.
    pub(super) fn take(&mut self) -> Option<Vec<String>> {
        self.thread.as_ref().filter(|thread| thread.is_finished())?;
        self.join()
    }

    /// Waits for the thread: its rows, or the one row that says why it stopped.
    fn join(&mut self) -> Option<Vec<String>> {
        let thread = self.thread.take()?;
        Some(match thread.join() {
            Ok(rows) => rows,
            Err(panic) => vec![format!(
                "mcp: the listing stopped: {}",
                crate::panic_text(&*panic)
            )],
        })
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        // The person is leaving: every server is killed and reaped before the process ends.
        // No frame is left to show the rows, and std's panic hook names a panic as it happens.
        self.cancel.store(true, Ordering::Release);
        self.join();
    }
}

/// The rows of one listing, or the one row that says why there is none.
fn rows(cancelled: &AtomicBool) -> Vec<String> {
    let read = match process_env() {
        Ok(read) => read,
        Err(cause) => return vec![cause.to_string()],
    };
    match listing(&read, cancelled) {
        Ok(rows) => rows,
        Err(cause) => vec![cause.to_string()],
    }
}
