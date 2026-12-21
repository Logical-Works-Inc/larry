//! The blocking completion client: one exchange per attempt, on connections the client
//! keeps, retried within the config's `lgwks_std::retry::RetryPolicy` at the waits
//! `super::pacing` sets, with every bound checked before a byte is sent.

use std::sync::Arc;
use std::time::Duration;

use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::http::{BodyPolicy, Error as HttpError, FailureKind, Options, RedirectPolicy};
use lgwks_std::json::Value;

use super::config::ModelConfig;
use super::exchange::{Cancel, Exchanges, Heard};
use super::pacing::{self, Jitter};
use super::route::Kind;
use super::stream::{self, Gather};
use super::wire;
use super::{
    Completion, Limiter, MAX_MESSAGES, MAX_REPLY_BYTES, Message, ModelError, RouteError, Tool,
};

/// The `User-Agent` every request names itself with (larry#230): a gateway that
/// meters or routes by client sees Larry and its version, not the HTTP library's.
const USER_AGENT: &str = concat!("larry/", env!("CARGO_PKG_VERSION"));
/// The Anthropic API version every Messages request names (larry#205): the API
/// refuses a request without one.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Tokens a price's micro-dollar rate covers: prices are micro-dollars per
/// million tokens, so a tokens-times-price product is picodollars.
const TOKENS_PER_MILLION: u64 = 1_000_000;

/// One encoded completion request: its body and how many messages it carries.
/// Only [`ModelClient::encode`] builds one, and [`ModelClient::send`] checks its
/// bounds before any byte leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    /// The encoded body.
    body: Vec<u8>,
    /// The messages it carries.
    messages: usize,
    /// Whether it offers tools, so its reply may call one.
    offered: bool,
    /// Whether it asks the gateway to stream its reply (larry#508).
    streamed: bool,
}

impl Request {
    /// The encoded body's length in bytes: what the route's request bound reads.
    pub(crate) const fn bytes(&self) -> usize {
        self.body.len()
    }

    /// The encoded body: the bytes the call's effect binds to (larry#769).
    pub(crate) fn body(&self) -> &[u8] {
        &self.body
    }

    /// The messages it carries.
    #[cfg(test)]
    pub(crate) const fn messages(&self) -> usize {
        self.messages
    }
}

/// A blocking completion client for the route's provider kind.
///
/// Built per task from the route the task resolved to (larry#201). Its calls go through
/// one `lgwks_std::http::Client`, so the connection a call opens serves the next one
/// (larry#692); two model clients never share a connection.
pub struct ModelClient {
    /// Everything one completion needs, fixed at construction.
    config: ModelConfig,
    /// The timeline the retry budget is measured on (larry#436, SD-4): the caller
    /// injects it, so a seeded run on a virtual clock drives the deadline and no
    /// retry decision reads the wall.
    clock: Clock,
    /// Waits out one retry backoff and says whether to retry. The caller owns
    /// the wait and cancellation: the executor and the `larry model` check refuse
    /// any wait that is not zero, and a test records the wait. A `false` stops
    /// retrying and the last refusal is returned.
    pause: Box<dyn Fn(Duration) -> bool + Send + Sync>,
    /// Reported token usage for this tenant's route in this process.
    limiter: Arc<Limiter>,
    /// Authenticated tenant, part of the limiter key.
    tenant: String,
    /// Resolved route, part of the limiter key.
    route: String,
    /// Seeded per run, so replay gives the same retry sequence and two runs
    /// refused at once do not return together (larry#509).
    jitter: Jitter,
    /// The connections it keeps, and the exchange a cancel left.
    exchanges: Exchanges,
}

impl std::fmt::Debug for ModelClient {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("ModelClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl ModelClient {
    /// A client for `config` whose retry budget is measured on `clock` and whose
    /// retries wait through `pause`, which returns `false` to stop retrying
    /// (cancelled, or the caller will not wait).
    #[must_use]
    pub fn new(
        config: ModelConfig,
        clock: Clock,
        pause: impl Fn(Duration) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self::with_limiter(config, clock, Limiter::new(), "", "", pause)
    }

    /// This client drawing its retry jitter from the stream the run `run` names
    /// over its tenant and route. A client no run named waits the plain backoff.
    pub(crate) fn seeded(mut self, run: &str) -> Self {
        self.jitter = Jitter::seeded(&self.tenant, &self.route, run);
        self
    }

    /// A client sharing budget state with all calls for one executor process.
    pub(crate) fn with_limiter(
        config: ModelConfig,
        clock: Clock,
        limiter: Arc<Limiter>,
        tenant: impl Into<String>,
        route: impl Into<String>,
        pause: impl Fn(Duration) -> bool + Send + Sync + 'static,
    ) -> Self {
        // The route's address rule and lookup (larry#510) go on the kept client once:
        // set on each call, every call would dial anew (larry#692).
        let dialling = config.dialling().clone();
        let base_url = config.base_url().to_owned();
        Self {
            config,
            clock,
            pause: Box::new(pause),
            limiter,
            tenant: tenant.into(),
            route: route.into(),
            jitter: Jitter::none(),
            exchanges: Exchanges::under(move |options| dialling.applied(&base_url, options)),
        }
    }

    /// Run one completion, retrying 429 and 5xx within the retry budget.
    ///
    /// # Errors
    ///
    /// [`ModelError::BodyTooLarge`] before any send when the messages or the
    /// encoded request exceed their bound, and otherwise the typed failure of
    /// the last attempt. A config without a key cannot be built, so a client
    /// always has one.
    pub fn complete(&self, messages: &[Message]) -> Result<Completion, ModelError> {
        self.send(&self.encode(messages))
    }

    /// Whether `messages` pass the bounds [`ModelClient::complete`] checks before
    /// any send, asked without sending: the executor shares one prompt prefix
    /// across a brief only when every request of it fits the route (larry#230).
    pub(crate) fn fits(&self, messages: &[Message]) -> bool {
        self.within_bounds(&self.encode(messages))
    }

    /// The request for `messages`, encoded once: a terminal session measures the
    /// bytes it would send and then sends exactly those (larry#235).
    pub(crate) fn encode(&self, messages: &[Message]) -> Request {
        self.encode_offering(messages, &[])
    }

    /// [`ModelClient::encode`] offering `tools` in the route's shape.
    pub(crate) fn encode_offering(&self, messages: &[Message], tools: &[Tool]) -> Request {
        self.encoded(messages, tools, false)
    }

    /// [`ModelClient::encode_offering`] asking the gateway to stream its reply, with the
    /// route kind's prompt-cache hints (larry#508): what a terminal session sends, so the
    /// person sees the model write and each turn reads the turns before it from the cache.
    pub(crate) fn encode_heard(&self, messages: &[Message], tools: &[Tool]) -> Request {
        self.encoded(messages, tools, true)
    }

    /// The request for `messages` offering `tools`, streamed or not.
    fn encoded(&self, messages: &[Message], tools: &[Tool], streamed: bool) -> Request {
        let kind = self.config.kind();
        let (model, temperature) = (self.config.model(), self.config.temperature());
        let object = wire::members(kind, model, temperature, messages, tools);
        let body = if streamed {
            stream::heard(kind, object, &stream::cache_key(&self.tenant, &self.route))
        } else {
            Value::Object(object).to_string().into_bytes()
        };
        Request {
            body,
            messages: messages.len(),
            offered: !tools.is_empty(),
            streamed,
        }
    }

    /// Send an encoded `request`, retrying 429 and 5xx within the retry budget.
    ///
    /// # Errors
    ///
    /// As [`ModelClient::complete`]: [`ModelError::BodyTooLarge`] before any send
    /// past the message count or the route's request bound.
    pub(crate) fn send(&self, request: &Request) -> Result<Completion, ModelError> {
        self.send_unless(request, None)
    }

    /// [`ModelClient::send`] that a person's cancel can end: once `cancel` turns true the call
    /// returns [`ModelError::Cancelled`] within one poll, whatever the gateway does (larry#522).
    ///
    /// # Errors
    ///
    /// As [`ModelClient::send`], and [`ModelError::Cancelled`].
    pub(crate) fn send_unless(
        &self,
        request: &Request,
        cancel: Option<Cancel<'_>>,
    ) -> Result<Completion, ModelError> {
        self.send_heard(request, cancel, &mut |_| {})
    }

    /// [`ModelClient::send_unless`] that hands `heard` the text the model writes as each
    /// piece of a streamed reply lands (larry#508); a reply that is not streamed hands it
    /// nothing.
    ///
    /// # Errors
    ///
    /// As [`ModelClient::send_unless`].
    pub(crate) fn send_heard(
        &self,
        request: &Request,
        cancel: Option<Cancel<'_>>,
        heard: &mut dyn FnMut(&str),
    ) -> Result<Completion, ModelError> {
        if !self.within_bounds(request) {
            return Err(ModelError::BodyTooLarge);
        }
        if cancel.is_some_and(|cancelled| cancelled()) {
            return Err(ModelError::Cancelled);
        }
        // The pending hold the budgets check: the request's own size as
        // tokens and its price at the dearer route rate, settled to the
        // reported usage once the gateway answers and released on any failure.
        let reserve_tokens = match u64::try_from(request.bytes()) {
            Ok(value) => value,
            Err(_) => return Err(ModelError::BodyTooLarge),
        };
        let dearer = self.config.price_input().max(self.config.price_output());
        let reserve_micros = match u64::try_from(
            u128::from(reserve_tokens)
                .saturating_mul(u128::from(dearer))
                .div_euclid(u128::from(TOKENS_PER_MILLION)),
        ) {
            Ok(value) => value,
            Err(_) => return Err(ModelError::MoneyCostOverflow),
        };
        self.limiter.before(
            &self.tenant,
            &self.route,
            self.config.token_budget(),
            self.config.micro_budget(),
            reserve_tokens,
            reserve_micros,
        )?;
        let completion = match self.with_retry(request, cancel, heard) {
            Ok(completion) => completion,
            Err(refusal) => {
                // A cancelled call may already be billed upstream, so it settles at its hold,
                // never at zero (CWE-770); any other failure releases the hold.
                let spent = if refusal == ModelError::Cancelled {
                    (reserve_tokens, reserve_micros)
                } else {
                    (0, 0)
                };
                self.settle((reserve_tokens, reserve_micros), spent)?;
                return Err(refusal);
            }
        };
        // Prices are micro-dollars per million tokens and costs are whole
        // micro-dollars, so the tokens-times-price product is picodollars
        // until it is scaled back down (larry#204): recording the product
        // itself would spend a million budgets on one call.
        let spent = match completion.usage() {
            Some(usage) => {
                let prompt = u128::from(usage.prompt_tokens);
                let produced = u128::from(usage.completion_tokens);
                let pico = prompt
                    .saturating_mul(u128::from(self.config.price_input()))
                    .saturating_add(
                        produced.saturating_mul(u128::from(self.config.price_output())),
                    );
                let micros = pico.div_euclid(u128::from(TOKENS_PER_MILLION));
                match u64::try_from(micros) {
                    Ok(value) => (
                        usage.prompt_tokens.saturating_add(usage.completion_tokens),
                        value,
                    ),
                    Err(_overflow) => {
                        self.settle((reserve_tokens, reserve_micros), (0, 0))?;
                        return Err(ModelError::MoneyCostOverflow);
                    }
                }
            }
            None => {
                // A gateway that reports no usage spent the call anyway: many
                // OpenAI-compatible proxies omit `usage`, and one that omits
                // it on purpose would otherwise spend nothing (larry#204,
                // CWE-770). Settle at the reservation (the request size as
                // tokens, priced at the dearer route rate), never at zero.
                (reserve_tokens, reserve_micros)
            }
        };
        self.settle((reserve_tokens, reserve_micros), spent)?;
        Ok(completion)
    }

    /// Replaces one call's `held` tokens and micro-dollars with what it `spent`.
    fn settle(&self, held: (u64, u64), spent: (u64, u64)) -> Result<(), ModelError> {
        self.limiter
            .record(&self.tenant, &self.route, held.0, held.1, spent.0, spent.1)
    }

    /// The route's request body bound, in bytes.
    pub(crate) const fn request_bound(&self) -> usize {
        self.config.request_bytes()
    }

    /// Whether `request` is within the message count and the route's body bound.
    const fn within_bounds(&self, request: &Request) -> bool {
        request.messages <= MAX_MESSAGES && request.body.len() <= self.request_bound()
    }

    /// Attempt the exchange until it succeeds, fails terminally, or the retry
    /// budget and deadline run out. `max_attempts` counts the first try, so a
    /// policy of three sends at most three requests. The deadline is the time
    /// spent on the injected clock since the first try (larry#436).
    fn with_retry(
        &self,
        request: &Request,
        cancel: Option<Cancel<'_>>,
        heard: &mut dyn FnMut(&str),
    ) -> Result<Completion, ModelError> {
        let policy = self.config.retry();
        let started = self.clock.now();
        let mut failures: u32 = 0;
        loop {
            let refusal = match self.attempt(request, cancel, heard) {
                Ok(completion) => return Ok(completion),
                Err(refusal) => refusal,
            };
            if !is_retryable(&refusal) {
                return Err(refusal);
            }
            let retry_index = failures;
            failures = failures.saturating_add(1);
            let elapsed = self.clock.now().saturating_sub(started);
            if !policy.should_retry(failures, elapsed) {
                return Err(refusal);
            }
            let remaining = policy.deadline.saturating_sub(elapsed);
            // RFC 9110 15.5.20 / 10.2.3: a Retry-After hint is a floor, never
            // shortened; a hint past the deadline cannot be honoured, so the
            // 429 is the answer.
            let hint = retry_after_wait(&refusal);
            if hint.is_some_and(|hinted| hinted > remaining) {
                return Err(refusal);
            }
            let wait = self.jitter.wait(policy, retry_index, hint)?.min(remaining);
            if !(self.pause)(wait) {
                return Err(refusal);
            }
        }
    }

    /// One exchange: post the body, read the reply, and map the outcome.
    fn attempt(
        &self,
        request: &Request,
        cancel: Option<Cancel<'_>>,
        heard: &mut dyn FnMut(&str),
    ) -> Result<Completion, ModelError> {
        // `timeout` bounds each phase; `deadline` bounds the whole exchange, so a
        // gateway trickling bytes cannot hold one attempt past the configured bound.
        let kind = self.config.kind();
        let mut options = Options::default()
            .timeout(self.config.timeout())
            .deadline(self.config.timeout())
            .max_body_bytes(MAX_REPLY_BYTES)
            .body_policy(BodyPolicy::Whole)
            // A gateway must never move the prompt to a host the route did not
            // name: the 3xx is the answer, not a step to follow (larry#327).
            .redirect_policy(RedirectPolicy::NoFollow)
            // `Options` already sends a `User-Agent` of its own; the setter replaces it,
            // where a `header` would add a second one.
            .user_agent(USER_AGENT);
        match kind {
            Kind::OpenAiChat | Kind::OpenAiResponses => {
                options =
                    options.header("Authorization", format!("Bearer {}", self.config.api_key()));
            }
            Kind::AnthropicMessages => {
                options = options.header("x-api-key", self.config.api_key().to_owned());
                options = options.header("anthropic-version", ANTHROPIC_VERSION);
            }
        }
        let url = format!("{}{}", self.config.base_url(), kind.path());
        if request.streamed {
            return self.attempt_streamed(url, request, options, cancel, heard);
        }
        let response = self.exchanges.post(url, &request.body, options, cancel)?;
        self.answered(
            request,
            response.status(),
            response.headers(),
            response.body(),
        )
    }

    /// One streamed exchange: each event is gathered as it lands and its text handed to
    /// `heard`, then the gathered reply is judged as a whole one is. A gateway that answers
    /// a streamed request with one document is read as before.
    fn attempt_streamed(
        &self,
        url: String,
        request: &Request,
        options: Options,
        cancel: Option<Cancel<'_>>,
        heard: &mut dyn FnMut(&str),
    ) -> Result<Completion, ModelError> {
        let mut gather = Gather::new(self.config.kind());
        let mut head = None;
        let mut whole = None;
        self.exchanges
            .post_streamed(url, &request.body, options, cancel, &mut |message| {
                match message {
                    Heard::Head { status, headers } => head = Some((status, headers)),
                    Heard::Body(body) => whole = Some(body),
                    Heard::Event(data) => {
                        let said = gather.event(&data)?;
                        if !said.is_empty() {
                            heard(&said);
                        }
                    }
                }
                Ok(())
            })?;
        let (status, headers) = head.ok_or_else(|| ModelError::ExchangeLost {
            reason: String::from("the stream ended before its status"),
        })?;
        let body = match whole {
            Some(body) => body,
            None => gather.finish()?,
        };
        self.answered(request, status, &headers, &body)
    }

    /// The completion an answer of `status` with `headers` and `body` gives `request`.
    fn answered(
        &self,
        request: &Request,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<Completion, ModelError> {
        let kind = self.config.kind();
        if !(200..300).contains(&status) {
            let retry_after = headers
                .iter()
                .find(|header| header.0.eq_ignore_ascii_case("retry-after"))
                .and_then(|header| pacing::retry_after(&header.1, self.clock.now()));
            return Err(wire::status_error(status, retry_after, body));
        }
        if request.offered {
            wire::parse_called(kind, body)
        } else {
            wire::parse_completion(kind, body)
        }
    }
}

/// Only 429 and 5xx retry: the gateway answered and said "not now". A
/// timeout or a cut connection may already have spent tokens upstream, so the
/// caller (the executor, #85) decides whether to pay again. Every other 4xx,
/// every malformed reply and every bound refusal is terminal.
fn is_retryable(refusal: &ModelError) -> bool {
    matches!(
        refusal,
        ModelError::RateLimited { .. } | ModelError::Server { .. }
    )
}

/// The wait the gateway asked for on a 429, when it asked for one.
fn retry_after_wait(refusal: &ModelError) -> Option<Duration> {
    if let ModelError::RateLimited {
        retry_after: Some(seconds),
    } = *refusal
    {
        Some(Duration::from_secs(seconds))
    } else {
        None
    }
}

/// Fold an `lgwks_std::http` failure into this module's typed error. A timeout and a body past
/// its bound have their own variants; every other failure keeps the estate error whole, its
/// stage and kind included (larry#434).
pub(super) fn map_transport(error: HttpError) -> ModelError {
    match error {
        HttpError::BodyTooLarge { .. } => ModelError::BodyTooLarge,
        // The answer is dropped: a remote caller is not told what the name resolves to here.
        HttpError::AddressRefused { host, .. } => {
            ModelError::Destination(Box::new(RouteError::ResolvesPrivate { host }))
        }
        HttpError::Failure {
            kind: FailureKind::Timeout,
            ..
        } => ModelError::Timeout,
        other @ (HttpError::InvalidUrl
        | HttpError::Failure { .. }
        | HttpError::RedirectLimitTooLarge { .. }
        | HttpError::ProxyBypassesAddressRule
        | _) => ModelError::Transport(other),
    }
}

/// A refused connection keeps its stage and kind, in the message and as the source, so an
/// operator tells a bad host from a dead network (larry#434). Source: `lgwks_std::http::Error`.
#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use lgwks_std::http::{Error as HttpError, FailureKind, FailureStage};

    use super::{ModelError, map_transport};

    #[test]
    fn a_transport_failure_keeps_its_stage_and_kind() {
        let resolve = HttpError::Failure {
            stage: FailureStage::Resolve,
            kind: FailureKind::Transport,
            cause: None,
        };
        let mapped = map_transport(resolve.clone());
        assert_eq!(mapped, ModelError::Transport(resolve));
        let text = mapped.to_string();
        assert!(
            text.contains("Resolve") && text.contains("Transport"),
            "the message names the stage and kind: {text}"
        );
        assert!(mapped.source().is_some(), "the estate error is the source");
        let timeout = HttpError::Failure {
            stage: FailureStage::Connect,
            kind: FailureKind::Timeout,
            cause: None,
        };
        assert_eq!(map_transport(timeout), ModelError::Timeout);
        assert_eq!(
            map_transport(HttpError::BodyTooLarge { limit: 1 }),
            ModelError::BodyTooLarge
        );
        assert!(matches!(
            map_transport(HttpError::InvalidUrl),
            ModelError::Transport(HttpError::InvalidUrl)
        ));
    }
}
