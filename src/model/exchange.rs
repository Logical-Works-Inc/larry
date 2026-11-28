//! One HTTP exchange a person's cancel can leave (larry#522, ADR 0157), on connections the model
//! client keeps (larry#692, ADR 0172). Every exchange of one client goes through one
//! `lgwks_std::http::Client`, so a later call to the route reuses the connection an earlier one
//! opened and pays no second TCP and TLS handshake. A POST that fails on a kept connection is not
//! sent again: it may already have been received and billed (RFC 9112 section 9.3.1 retries only
//! what is idempotent). `lgwks_std::http` is blocking and takes no cancel, so an exchange with a
//! cancel to hear runs on its own named thread while the caller waits beside it and polls the
//! cancel. A caller that leaves is answered at once; the thread is held by the client that started
//! it, ends at the route's deadline, and until then that client sends nothing more.

use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_std::http::{Client, Options, PoolConfig, Response};

use super::ModelError;
use super::client::map_transport;

/// The longest a waiting caller goes without looking at the cancel.
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// How long a kept connection may sit idle: long enough to outlast a command a turn runs between
/// two calls (the library's 15 s would drop it), and under the 60 s at which common load balancers
/// close an idle connection.
const IDLE_AGE: Duration = Duration::from_secs(50);

/// What one exchange came to.
type Answer = Result<Response, ModelError>;

/// The cancel a waiting exchange polls.
pub(super) type Cancel<'cancel> = &'cancel dyn Fn() -> bool;

/// Sets a route's address rule and name lookup on the kept client's options.
type Dial = Box<dyn Fn(Options) -> Options + Send + Sync>;

/// One client's exchanges: the connections it keeps, and at most the one exchange its caller
/// left, held until it ends. A client is one tenant, route and key, so no connection is shared
/// past them.
#[derive(Default)]
pub(super) struct Exchanges {
    /// The exchange a cancelled caller left running.
    left: Mutex<Option<JoinHandle<Answer>>>,
    /// Built from the first exchange's options; its connections serve every later one.
    kept: OnceLock<Client>,
    /// Applied to the kept client once. An exchange's own options carry no address rule or
    /// lookup, so it keeps the client's and stays on the kept connections.
    dial: Option<Dial>,
}

impl std::fmt::Debug for Exchanges {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The kept client holds the options, and with them the route's key.
        out.debug_struct("Exchanges").finish_non_exhaustive()
    }
}

impl Exchanges {
    /// Exchanges whose kept client dials as `dial` sets its options (larry#510): every
    /// exchange is judged by that rule, on a kept connection too.
    pub(super) fn under(dial: impl Fn(Options) -> Options + Send + Sync + 'static) -> Self {
        Self {
            dial: Some(Box::new(dial)),
            ..Self::default()
        }
    }

    /// Posts `body` as JSON to `url`. With no `cancel` the caller's thread does the exchange;
    /// with one it returns [`ModelError::Cancelled`] within one poll of `cancel` turning true.
    pub(super) fn post(
        &self,
        url: String,
        body: &[u8],
        options: Options,
        cancel: Option<Cancel<'_>>,
    ) -> Answer {
        // Every call's options carry the kept client's pool: a call whose pool differs runs
        // on a one-shot connection.
        let pool = PoolConfig::default().max_idle_age(IDLE_AGE);
        let options = options.pool(pool);
        let client = self.client(&options, pool)?;
        let Some(cancel) = cancel else {
            return send(&client, &url, body, &options);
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
            client,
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

    /// The client every exchange goes through, built on the first one. A clone shares its
    /// connections.
    fn client(&self, options: &Options, pool: PoolConfig) -> Result<Client, ModelError> {
        if let Some(client) = self.kept.get() {
            return Ok(client.clone());
        }
        let own = options.clone();
        let dialled = match self.dial.as_ref() {
            Some(dial) => dial(own),
            None => own,
        };
        let built = Client::with_pool(dialled, pool).map_err(map_transport)?;
        Ok(self.kept.get_or_init(|| built).clone())
    }

    /// The left exchange, under its lock.
    fn left(&self) -> Result<MutexGuard<'_, Option<JoinHandle<Answer>>>, ModelError> {
        self.left.lock().map_err(|cause| lost(&cause))
    }
}

/// What one exchange's thread owns.
struct Job {
    /// The kept connections it posts on.
    client: Client,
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
        let answer = send(&self.client, &self.url, &self.body, &self.options);
        drop(self.running);
        answer
    }
}

/// One blocking exchange.
fn send(client: &Client, url: &str, body: &[u8], options: &Options) -> Answer {
    client
        .post_with(url, "application/json", body, options)
        .map_err(map_transport)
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
