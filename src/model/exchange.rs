//! One HTTP exchange a person's cancel can leave (larry#522, ADR 0155). `lgwks_std::http` is
//! blocking and takes no cancel, so an exchange with a cancel to hear runs on its own named
//! thread while the caller waits beside it and polls the cancel. A caller that leaves is
//! answered at once; the thread is held by the client that started it, ends at the route's
//! deadline, and until then that client sends nothing more.

use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_std::http::{self, Options, Response};

use super::ModelError;
use super::client::map_transport;

/// The longest a waiting caller goes without looking at the cancel.
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// What one exchange came to.
type Answer = Result<Response, ModelError>;

/// The cancel a waiting exchange polls.
pub(super) type Cancel<'cancel> = &'cancel dyn Fn() -> bool;

/// One client's exchanges: at most the one its caller left is held, until it ends.
#[derive(Debug, Default)]
pub(super) struct Exchanges(Mutex<Option<JoinHandle<Answer>>>);

impl Exchanges {
    /// Posts `body` as JSON to `url`. With no `cancel` the caller's thread does the exchange;
    /// with one it returns [`ModelError::Cancelled`] within one poll of `cancel` turning true.
    pub(super) fn post(
        &self,
        url: String,
        body: &[u8],
        options: Options,
        cancel: Option<Cancel<'_>>,
    ) -> Answer {
        let Some(cancel) = cancel else {
            return send(&url, body, &options);
        };
        if self
            .left()?
            .as_ref()
            .is_some_and(|left| !left.is_finished())
        {
            return Err(ModelError::CallOpen);
        }
        if cancel() {
            return Err(ModelError::Cancelled);
        }
        let (running, ending) = sync_channel::<()>(0);
        let job = Job {
            url,
            body: body.to_vec(),
            options,
            running,
        };
        let exchange = std::thread::Builder::new()
            .name(String::from("larry-model-call"))
            .spawn(|| job.run())
            .map_err(|cause| lost(&cause))?;
        loop {
            match ending.recv_timeout(CANCEL_POLL) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) if cancel() => {
                    *self.left()? = Some(exchange);
                    return Err(ModelError::Cancelled);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        match exchange.join() {
            Ok(answer) => answer,
            Err(panic) => Err(lost(&crate::panic_text(&*panic))),
        }
    }

    /// The left exchange, under its lock.
    fn left(&self) -> Result<MutexGuard<'_, Option<JoinHandle<Answer>>>, ModelError> {
        self.0.lock().map_err(|cause| lost(&cause))
    }
}

/// What one exchange's thread owns.
struct Job {
    /// Where it posts.
    url: String,
    /// What it posts.
    body: Vec<u8>,
    /// How it posts.
    options: Options,
    /// Closed once the thread has its answer, or unwinds.
    running: SyncSender<()>,
}

impl Job {
    /// The exchange, on the thread that runs it.
    fn run(self) -> Answer {
        let answer = send(&self.url, &self.body, &self.options);
        drop(self.running);
        answer
    }
}

/// One blocking exchange.
fn send(url: &str, body: &[u8], options: &Options) -> Answer {
    http::post_with(url, "application/json", body, options).map_err(map_transport)
}

/// An exchange this process could not run to an answer.
fn lost(cause: &dyn std::fmt::Display) -> ModelError {
    ModelError::ExchangeLost {
        reason: cause.to_string(),
    }
}

#[cfg(test)]
#[path = "sim_exchange.rs"]
mod sim;
