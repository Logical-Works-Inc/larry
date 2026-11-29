//! `larry serve`: the HTTP host on lgwks_bot's app edge (larry#88, ADR 0021),
//! with a bearer key per service tenant (larry#89, ADR 0022), a revoke that
//! lands on SIGHUP and a key cap (larry#210, ADR 0040), over TLS with a
//! certificate (larry#505, ADR 0192) and else on a loopback address only
//! (larry#728, ADR 0188).
//!
//! Larry builds one [`App`] and serves it with `App::serve`, so the estate's
//! edge owns the framing, the `/t/{tenant}/...` prefix, the body ceiling, the
//! mailboxes and their refusals; Larry owns the routes, the keys, the address and
//! the stop. The authenticator does no I/O, so it reads a snapshot of the
//! digests; the signal watcher re-reads the store on SIGHUP and swaps it. The
//! edge has no TLS, so with a certificate the edge takes a loopback port of its
//! own and [`front`] takes the public one; without one a bearer key is only ever
//! served inside this host. What the host did is said and counted by `observe`
//! (larry#727, ADR 0189), which `App::observe` tells of every answer the edge
//! writes (larry#504).

mod error;
mod front;
mod observe;
mod receipts;
mod requests;
mod submit;
mod tls;

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::{Arc, RwLock};

use lgwks_bot::app::{Answered, App, Effect, Method, Principal, RequestHeaders};
use lgwks_bot::rt::edge::EdgeStop;
use lgwks_bot::rt::sync::CancellationToken;
use lgwks_std::hash::Digest;

use crate::executor::{ExecError, admit_name, state_ledger};

pub use error::ServeError;
use observe::{Heard, Observed, Refusal, Route};

/// The variable naming the address `larry serve` binds.
const ADDR_VAR: &str = "LARRY_SERVE_ADDR";

/// The port bound when [`ADDR_VAR`] is unset.
const DEFAULT_PORT: u16 = 8787;

/// The address bound when [`ADDR_VAR`] is unset: loopback only, built from the address family so
/// no endpoint is written into the binary as text.
fn default_addr() -> String {
    SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)).to_string()
}

/// The probe's path below the tenant prefix.
pub const HEALTH_PATH: &str = "/healthz";

/// The path that answers who a key names.
const WHOAMI_PATH: &str = "/whoami";

/// The path that answers a tenant's own counts.
const METRICS_PATH: &str = "/metrics";

/// The app's name on the edge.
const APP_NAME: &str = "larry";

/// The mark every issued key starts with, so a leaked one is recognisable.
const KEY_PREFIX: &str = "lk_";

/// Random bytes in a key: 256 bits.
const KEY_BYTES: usize = 32;

/// Tenants with a key: the edge's own tenant ceiling.
const MAX_TENANT_KEYS: u32 = 65_536;

/// A tenant name is 1..=64 bytes, as the edge reads it.
const MAX_TENANT_BYTES: usize = 64;

/// The probe's fixed body: no clock, version, counter or tenant data.
const HEALTH_BODY: &str = "{\"status\":\"ok\",\"service\":\"larry\"}";

/// Where `larry serve` listens, the key digests it admits and the state
/// directory it reloads them from.
#[derive(Debug)]
pub struct Settings {
    /// The address to bind; port 0 asks the system for a free one.
    addr: SocketAddr,
    /// Each keyed tenant's key digest, read at start and on each SIGHUP.
    keys: Keys,
    /// `LARRY_STATE_DIR`, the directory a reload reads the store from.
    state: String,
    /// The certificate and key the port speaks TLS with, when they are set.
    tls: Option<Arc<rustls::ServerConfig>>,
}

impl Settings {
    /// Settings from `read` (the process environment in the binary): [`ADDR_VAR`]
    /// when set, else loopback on [`DEFAULT_PORT`]; the certificate and key when
    /// set, and without them a loopback address only; then the key digests in
    /// `LARRY_STATE_DIR`'s store.
    ///
    /// # Errors
    ///
    /// [`ServeError::Address`], [`ServeError::TlsHalf`], [`ServeError::TlsRead`],
    /// [`ServeError::TlsPem`], [`ServeError::TlsRefused`],
    /// [`ServeError::Plaintext`], [`ServeError::Store`] (unset or failed state
    /// directory), [`ServeError::KeyCap`] past the cap, and
    /// [`ServeError::Digest`] for a damaged row.
    pub fn from_env(read: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let value = match read(ADDR_VAR) {
            Some(set) => set,
            None => default_addr(),
        };
        let addr = match value.trim().parse::<SocketAddr>() {
            Ok(addr) => addr,
            Err(cause) => return Err(ServeError::Address { value, cause }),
        };
        let tls = tls::load(&read)?;
        if tls.is_none() && !addr.ip().is_loopback() {
            return Err(ServeError::Plaintext { addr });
        }
        let state = read("LARRY_STATE_DIR")
            .filter(|value| !value.is_empty())
            .ok_or(ServeError::Store(ExecError::StateDirUnset))?;
        let keys = Keys::load(&store_env(&state))?;
        Ok(Self {
            addr,
            keys,
            state,
            tls,
        })
    }
}

/// A reader that answers only `LARRY_STATE_DIR`, with `state`, so the store opens
/// the same directory at start and on every reload.
fn store_env(state: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |name: &str| (name == "LARRY_STATE_DIR").then(|| String::from(state))
}

/// Each keyed tenant's key digest, and the fixed digest an unknown tenant is
/// compared with.
#[derive(Debug)]
struct Keys {
    /// Each keyed tenant's digest, in name order.
    digests: BTreeMap<Box<str>, Digest>,
    /// The digest of a fixed token no key holds: an unknown tenant pays the same
    /// one compare as a known tenant with a wrong key.
    unheld: Digest,
}

impl Keys {
    /// The keys over `digests`, with the fixed unheld digest.
    fn from_digests(digests: BTreeMap<Box<str>, Digest>) -> Self {
        Self {
            digests,
            unheld: lgwks_std::hash::blake3(b"larry serve: no tenant holds this key"),
        }
    }

    /// The digests in the store, at most [`MAX_TENANT_KEYS`]. A store past the cap
    /// is refused with its count, never truncated; a count that cannot be read as
    /// `usize` is treated as past the cap.
    fn load(read: &impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let ledger = state_ledger(read).map_err(ServeError::Store)?;
        let rows = ledger
            .tenant_keys(MAX_TENANT_KEYS.saturating_add(1))
            .map_err(ServeError::Store)?;
        // The store's own count is the ceiling's unit, so the compare needs no conversion: a store
        // past the cap is refused with the count it holds, never truncated.
        let count = ledger.tenant_key_count().map_err(ServeError::Store)?;
        if count > i64::from(MAX_TENANT_KEYS) {
            return Err(ServeError::KeyCap {
                count,
                cap: MAX_TENANT_KEYS,
            });
        }
        let mut digests = BTreeMap::new();
        for (tenant, hex) in rows {
            let digest = Digest::from_hex(&hex).map_err(|cause| ServeError::Digest {
                tenant: tenant.clone(),
                cause,
            })?;
            digests.insert(tenant.into_boxed_str(), digest);
        }
        Ok(Self::from_digests(digests))
    }

    /// The digest `tenant` is compared with: its own, or the unheld when it holds
    /// no key. Every tenant gets one, so the compare always runs.
    fn stored(&self, tenant: &str) -> &Digest {
        match self.digests.get(tenant) {
            Some(digest) => digest,
            None => &self.unheld,
        }
    }

    /// The principal `token` names for `tenant`: the tenant, when the token hashes
    /// to [`Keys::stored`] in constant time and the tenant holds a key. The compare
    /// runs for an unknown tenant too, so the answer does not show which names hold
    /// keys. A name that spells the nil or max UUID is no principal, whatever the
    /// store holds for it (larry#480).
    fn admit(&self, tenant: &str, token: &str) -> Option<Principal> {
        let matched = lgwks_std::hash::blake3(token.as_bytes()).ct_eq(self.stored(tenant));
        if matched && self.digests.contains_key(tenant) && admit_name(tenant).is_ok() {
            Principal::new(tenant)
        } else {
            None
        }
    }
}

/// The edge's judgement of one request against the snapshot. A poisoned snapshot
/// admits no one, so a panicked writer fails closed.
fn judge(snapshot: &RwLock<Keys>, tenant: &str, token: &str) -> Option<Principal> {
    match snapshot.read() {
        Ok(keys) => keys.admit(tenant, token),
        Err(std::sync::PoisonError { .. }) => None,
    }
}

/// Re-reads the store and swaps the snapshot, returning how many tenants hold a
/// key now. A store that cannot be read, or is past the cap, swaps in no keys and
/// returns its cause: the reload fails closed.
fn reload(snapshot: &RwLock<Keys>, state: &str) -> Result<usize, ServeError> {
    let (keys, outcome) = match Keys::load(&store_env(state)) {
        Ok(keys) => (keys, Ok(())),
        Err(cause) => (Keys::from_digests(BTreeMap::new()), Err(cause)),
    };
    let count = keys.digests.len();
    let mut current = snapshot.write().map_err(|poisoned| ServeError::Snapshot {
        cause: poisoned.to_string(),
    })?;
    *current = keys;
    outcome.map(|()| count)
}

/// Whether `tenant` holds a key in the snapshot; a poisoned one holds none.
fn keyed(snapshot: &RwLock<Keys>, tenant: &str) -> bool {
    match snapshot.read() {
        Ok(keys) => keys.digests.contains_key(tenant),
        Err(std::sync::PoisonError { .. }) => false,
    }
}

/// Whether `name` is a tenant name the edge reads.
fn is_tenant(name: &str) -> bool {
    (1..=MAX_TENANT_BYTES).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Refuses a tenant name the edge would refuse, before any store is touched.
fn check_tenant(name: &str) -> Result<(), ServeError> {
    if is_tenant(name) {
        Ok(())
    } else {
        Err(ServeError::BadTenant {
            value: String::from(name),
        })
    }
}

/// `larry serve key <tenant>`: draw a key for `tenant`, store its digest in the
/// state directory and return the key, which is never stored or shown again.
///
/// # Errors
///
/// [`ServeError::BadTenant`] for a name the edge would refuse,
/// [`ServeError::ReservedTenant`] for one that spells the nil or max UUID,
/// [`ServeError::Entropy`] when the OS has none, [`ServeError::KeysFull`] for a
/// new tenant when the store holds [`MAX_TENANT_KEYS`] keys (a rotation still
/// succeeds), and [`ServeError::Store`] when the store fails.
pub fn issue_key(
    read: impl Fn(&str) -> Option<String>,
    tenant: &str,
) -> Result<String, ServeError> {
    check_tenant(tenant)?;
    // Not part of `check_tenant`: a revoke must still remove a key an older
    // build stored under such a name.
    admit_name(tenant).map_err(|cause| ServeError::ReservedTenant { cause })?;
    let secret = lgwks_std::random::bytes::<KEY_BYTES>().map_err(ServeError::Entropy)?;
    let key = format!("{KEY_PREFIX}{}", lgwks_std::hex::encode(secret));
    let digest = lgwks_std::hash::blake3(key.as_bytes()).to_hex();
    let written = state_ledger(&read)
        .and_then(|ledger| ledger.set_tenant_key(tenant, &digest, MAX_TENANT_KEYS))
        .map_err(ServeError::Store)?;
    if !written {
        return Err(ServeError::KeysFull {
            cap: MAX_TENANT_KEYS,
        });
    }
    Ok(key)
}

/// `larry serve revoke <tenant>`: delete the tenant's key digest from the state
/// directory's store. A running host refuses the key from its next SIGHUP, and a
/// stopped one at its next start.
///
/// # Errors
///
/// [`ServeError::BadTenant`] for a name the edge would refuse,
/// [`ServeError::NoKey`] when the tenant holds no key, and [`ServeError::Store`]
/// when the store fails.
pub fn revoke_key(read: impl Fn(&str) -> Option<String>, tenant: &str) -> Result<(), ServeError> {
    check_tenant(tenant)?;
    let removed = state_ledger(&read)
        .and_then(|ledger| ledger.remove_tenant_key(tenant))
        .map_err(ServeError::Store)?;
    if removed {
        Ok(())
    } else {
        Err(ServeError::NoKey {
            tenant: String::from(tenant),
        })
    }
}

/// The routes Larry answers itself, each a transition on its tenant's cell, behind
/// the key check. `observed` is told of each refusal by the check, of each request a
/// route answers, and of every answer the edge wrote.
fn app(snapshot: Arc<RwLock<Keys>>, observed: &Arc<Observed>) -> App<()> {
    let refusals = Arc::clone(observed);
    let edge = Arc::clone(observed);
    let handler = |route: Route| {
        let observed = Arc::clone(observed);
        move |_: &mut (), who: &Principal, (): ()| {
            observed.served(who.as_str(), route);
            let body = match route {
                Route::Health => HEALTH_BODY.as_bytes().to_vec(),
                Route::Whoami => lgwks_std::json::json!({ "principal": who.as_str() })
                    .to_string()
                    .into_bytes(),
                Route::Metrics => observed.metrics(who.as_str()),
                // A submit and a receipt ask are answered on the command pool, by `submit`.
                Route::Tasks | Route::Receipts | Route::Receipt => Vec::new(),
            };
            vec![Effect::reply(200, body)]
        }
    };
    App::new(APP_NAME)
        .observe(move |answered: &Answered<'_>| edge.heard(&Heard::from(answered)))
        .authenticate(move |tenant: &str, headers: &RequestHeaders<'_>| {
            let bearer = headers.bearer();
            let who = bearer.and_then(|token| judge(&snapshot, tenant, token));
            if who.is_none() {
                let why = Refusal::of(keyed(&snapshot, tenant), bearer.is_some());
                refusals.refused(tenant, why);
            }
            who
        })
        .route_as(Method::GET, HEALTH_PATH, handler(Route::Health))
        .route_as(Method::GET, WHOAMI_PATH, handler(Route::Whoami))
        .route_as(Method::GET, METRICS_PATH, handler(Route::Metrics))
}

/// The signals `larry serve` watches, registered before the serving line is
/// written, so a stop sent as soon as it is read is never the default action.
/// SIGHUP re-reads the key store.
#[cfg(unix)]
struct Signals {
    /// SIGTERM: the orchestrator's stop.
    terminate: lgwks_bot::rt::signal::unix::Signal,
    /// SIGINT: an operator's Ctrl-C.
    interrupt: lgwks_bot::rt::signal::unix::Signal,
    /// SIGHUP: the operator's reload after `larry serve revoke`.
    hangup: lgwks_bot::rt::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    /// Register the three handlers on the process driver.
    fn register() -> Result<Self, ServeError> {
        use lgwks_bot::rt::signal::unix::{SignalKind, signal};
        lgwks_bot::rt::runtime::block_on(async {
            Ok(Self {
                terminate: signal(SignalKind::terminate()).map_err(ServeError::Signal)?,
                interrupt: signal(SignalKind::interrupt()).map_err(ServeError::Signal)?,
                hangup: signal(SignalKind::hangup()).map_err(ServeError::Signal)?,
            })
        })
    }

    /// Run `on_reload` on each SIGHUP until SIGTERM, SIGINT or `done`, which the
    /// edge cancels once it stopped by itself.
    fn wait(mut self, done: &CancellationToken, mut on_reload: impl FnMut()) {
        // lgwks_bot 9.0.0 moved both off the crate root (crates#1016).
        lgwks_bot::rt::runtime::block_on(async move {
            let mut serving = true;
            while serving {
                lgwks_bot::rt::select! {
                    _ = self.terminate.recv() => serving = false,
                    _ = self.interrupt.recv() => serving = false,
                    // A closed SIGHUP stream yields None: the pattern then disables this arm, so no reload loops.
                    Some(()) = self.hangup.recv() => on_reload(),
                    () = done.cancelled() => serving = false,
                }
            }
        });
    }
}

/// Ctrl-C, the one stop signal outside unix. A reload needs SIGHUP, so off unix a
/// revoke takes effect at the next start.
#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    /// Nothing to register ahead: Ctrl-C is watched once waiting starts.
    fn register() -> Result<Self, ServeError> {
        Ok(Self)
    }

    /// Wait for Ctrl-C, or for `done` once the edge stopped by itself.
    fn wait(self, done: &CancellationToken, _on_reload: impl FnMut()) {
        lgwks_bot::rt::runtime::block_on(async move {
            lgwks_bot::rt::select! {
                _ = lgwks_bot::rt::signal::ctrl_c() => {}
                () = done.cancelled() => {}
            }
        });
    }
}

/// The public listener and what the TLS front needs to carry it to the edge.
type Fronted = (TcpListener, SocketAddr, Arc<rustls::ServerConfig>);

/// The listener the edge serves, and with a certificate the front before it: the
/// edge then takes a loopback port the system picks.
fn behind_front(
    public: TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
) -> Result<(TcpListener, Option<Fronted>), ServeError> {
    let Some(config) = tls else {
        return Ok((public, None));
    };
    let inner = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(ServeError::Front)?;
    let edge = inner.local_addr().map_err(ServeError::Front)?;
    Ok((inner, Some((public, edge, config))))
}

/// `larry serve`: bind, register the stop and reload signals, `announce` the origin
/// clients reach and how many tenants hold a key, then serve until SIGTERM or SIGINT
/// and drain, submitted runs included; runs and receipt reads use `env`. Each SIGHUP re-reads
/// the key store and prints one reload line, and each refused bearer, answered route and
/// other answer of the edge, submits and receipt asks among them, prints one event line;
/// each SIGHUP and the stop print the request totals. With a certificate the origin is
/// `https` and a stop prints one line counting how the TLS connections ended.
///
/// The signal watcher and the TLS front are scoped threads the scope joins before
/// this returns. The line writer is joined too, unless its reader has stopped
/// reading, when the process exit ends it.
///
/// # Errors
///
/// [`ServeError::Bind`], [`ServeError::Signal`], [`ServeError::Announce`] from
/// `announce`, [`ServeError::Front`] from the TLS front, [`ServeError::Watcher`]
/// when the watcher panicked, [`ServeError::Writer`] when the line writer cannot
/// start or panicked, or [`ServeError::Host`] from the edge.
pub fn run(
    settings: Settings,
    env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    announce: impl FnOnce(&str, usize) -> io::Result<()>,
) -> Result<(), ServeError> {
    let bind_error = |cause| ServeError::Bind {
        addr: settings.addr,
        cause,
    };
    let public = TcpListener::bind(settings.addr).map_err(bind_error)?;
    let local = public.local_addr().map_err(bind_error)?;
    let (listener, fronted) = behind_front(public, settings.tls)?;
    let scheme = if fronted.is_some() { "https" } else { "http" };
    let signals = Signals::register()?;
    announce(&format!("{scheme}://{local}"), settings.keys.digests.len())
        .map_err(ServeError::Announce)?;
    let state = settings.state;
    let snapshot = Arc::new(RwLock::new(settings.keys));
    let (observed, writer) = observe::start()?;
    let app = submit::mount(app(Arc::clone(&snapshot), &observed), env, &observed);
    let stop = EdgeStop::new();
    let done = CancellationToken::new();
    let closing = CancellationToken::new();
    let served = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            signals.wait(&done, || {
                observed.totals();
                observed.reloaded(&reload(&snapshot, &state));
            });
            closing.cancel();
            stop.stop();
        });
        let front = fronted.map(|(public, edge, config)| {
            let (closing, done) = (closing.clone(), done.clone());
            let lines = Arc::clone(&observed);
            scope.spawn(move || {
                let limits = front::Limits::SERVE;
                let said = move |line: &lgwks_std::json::Value| lines.host_line(line);
                let served = lgwks_bot::rt::runtime::block_on(front::serve(
                    public, edge, config, limits, closing, said,
                ));
                // A front that failed leaves no way in, so the host stops.
                if served.is_err() {
                    done.cancel();
                }
                served
            })
        });
        let served = app.serve(listener, &stop).map_err(ServeError::Host);
        closing.cancel();
        done.cancel();
        watcher.join().map_err(|panic| ServeError::Watcher {
            cause: crate::panic_text(&*panic),
        })?;
        if let Some(front) = front {
            let tally = front
                .join()
                .map_err(|panic| io::Error::other(crate::panic_text(&*panic)))
                .and_then(|served| served)
                .map_err(ServeError::Front)?;
            observed.host_line(&tally.line());
        }
        served
    });
    // The edge returned, so its observer has heard every answer.
    observed.totals();
    let written = writer.finish(&observed);
    served.and(written)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::hint::black_box;
    use std::sync::{Arc, RwLock};

    use lgwks_std::seeded::Seeded;

    use super::{
        ADDR_VAR, HEALTH_BODY, Keys, ServeError, Settings, app, check_tenant, default_addr, judge,
        keyed, observe,
    };

    /// Keys for each of `names`, each holding `lk_<name>`.
    fn keys_for(names: &[&str]) -> Keys {
        let mut digests = BTreeMap::new();
        for name in names {
            let key = format!("lk_{name}");
            digests.insert(Box::from(*name), lgwks_std::hash::blake3(key.as_bytes()));
        }
        Keys::from_digests(digests)
    }

    #[test]
    fn an_unset_address_binds_loopback_only() -> Result<(), Box<dyn std::error::Error>> {
        let state = crate::executor::sim_tree::scratch("larry-serve-unit")?;
        let dir = state.display().to_string();
        let settings = Settings::from_env(|name| (name == "LARRY_STATE_DIR").then(|| dir.clone()))?;
        assert_eq!(
            settings.addr.to_string(),
            default_addr(),
            "the default is loopback"
        );
        assert!(
            settings.addr.ip().is_loopback(),
            "a first run exposes nothing"
        );
        assert_eq!(
            settings.keys.digests.len(),
            0,
            "a fresh store admits no one"
        );
        Ok(())
    }

    #[test]
    fn a_hostname_or_empty_address_is_refused_with_its_value() {
        for value in [
            "",
            "localhost:8787",
            "127.0.0.1",
            ":8787",
            "127.0.0.1:65536",
        ] {
            let refused =
                Settings::from_env(|name| (name == ADDR_VAR).then(|| String::from(value)));
            assert!(
                matches!(refused, Err(ServeError::Address { value: ref seen, .. }) if seen == value),
                "{value:?} is refused as an address, naming itself: {refused:?}"
            );
        }
    }

    #[test]
    fn no_state_directory_is_refused_before_binding() {
        let refused =
            Settings::from_env(|name| (name == ADDR_VAR).then(|| String::from("127.0.0.1:0")));
        assert!(
            matches!(refused, Err(ServeError::Store(_))),
            "no state directory, no key store: {refused:?}"
        );
    }

    #[test]
    fn tenant_names_follow_the_edge_rule_at_both_bounds() {
        let longest = "a".repeat(64);
        let past = "a".repeat(65);
        for (name, valid) in [
            ("a", true),
            (longest.as_str(), true),
            ("tenant_1-B", true),
            ("", false),
            (past.as_str(), false),
            ("a.b", false),
            ("a b", false),
            ("ü", false),
        ] {
            assert_eq!(check_tenant(name).is_ok(), valid, "{name:?}");
        }
    }

    #[test]
    fn a_key_admits_only_its_own_tenant() {
        let key = "lk_alpha";
        let keys = keys_for(&["alpha"]);
        assert_eq!(
            keys.admit("alpha", key)
                .map(|who| String::from(who.as_str())),
            Some(String::from("alpha")),
            "the key names its tenant"
        );
        assert!(
            keys.admit("beta", key).is_none(),
            "another tenant's path refuses it"
        );
        assert!(
            keys.admit("alpha", "lk_alphb").is_none(),
            "a near key is refused"
        );
        assert!(keys.admit("alpha", "").is_none(), "an empty key is refused");
    }

    /// A key an older build stored under a name that spells the nil or max UUID
    /// admits nobody, its own key included, while its neighbour is still admitted.
    #[test]
    fn a_stored_nil_tenant_key_admits_nobody() {
        let nil = "00000000-0000-0000-0000-000000000000";
        let max = "FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF";
        let keys = keys_for(&[nil, max, "alpha"]);
        for reserved in [nil, max] {
            assert!(
                keys.admit(reserved, &format!("lk_{reserved}")).is_none(),
                "{reserved}: a reserved name is no principal"
            );
        }
        assert!(
            keys.admit("alpha", "lk_alpha").is_some(),
            "a neighbour is still admitted"
        );
    }

    #[test]
    fn sim_unknown_tenant_takes_the_compare_path_for_every_seed() -> Result<(), Box<dyn Error>> {
        let keys = keys_for(&["alpha", "beta", "gamma"]);
        for seed in [1_u64, 2, 0x5EED_0089] {
            let mut rng = Seeded::from_seed(seed);
            for _ in 0..64 {
                let len = rng.index(64)?.saturating_add(1);
                let mut stranger = String::with_capacity(len);
                for _ in 0..len {
                    stranger.push(char::from(
                        b'a'.saturating_add(u8::try_from(rng.index(26)?)?),
                    ));
                }
                if keys.digests.contains_key(stranger.as_str()) {
                    continue;
                }
                assert!(
                    std::ptr::eq(keys.stored(&stranger), &raw const keys.unheld),
                    "seed {seed:#x}: an unknown tenant is compared with the unheld"
                );
                assert!(
                    keys.admit(&stranger, "lk_alpha").is_none(),
                    "seed {seed:#x}: an unknown tenant is refused"
                );
            }
            for known in ["alpha", "beta", "gamma"] {
                let stored = keys
                    .digests
                    .get(known)
                    .ok_or("a keyed tenant has a digest")?;
                assert!(
                    std::ptr::eq(keys.stored(known), stored),
                    "seed {seed:#x}: a known tenant is compared with its own digest"
                );
                assert!(
                    keys.admit(known, "lk_wrong").is_none(),
                    "seed {seed:#x}: a known tenant with a wrong key is refused"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_poisoned_key_lock_admits_no_one() {
        let snapshot = RwLock::new(keys_for(&["alpha"]));
        std::thread::scope(|scope| {
            let crashed = scope
                .spawn(|| {
                    let _held = snapshot.write();
                    assert!(black_box(false), "the writer dies holding the lock");
                })
                .join();
            assert!(crashed.is_err(), "the writer panicked holding the lock");
        });
        assert!(
            judge(&snapshot, "alpha", "lk_alpha").is_none(),
            "a poisoned snapshot admits even the right key"
        );
        assert!(
            !keyed(&snapshot, "alpha"),
            "and counts no refusal for the names it cannot read"
        );
    }

    #[test]
    fn the_app_passes_its_own_check_and_the_probes_are_not_counted() -> Result<(), Box<dyn Error>> {
        let (observed, writer) = observe::start()?;
        app(Arc::new(RwLock::new(keys_for(&[]))), &observed).check()?;
        let counted: lgwks_std::json::Value =
            lgwks_std::json::from_slice(&observed.metrics("app.probe"))?;
        let answered = counted.get("served_total").ok_or("served counts")?;
        for path in ["/healthz", "/whoami", "/metrics"] {
            assert_eq!(
                answered.get(path),
                Some(&lgwks_std::json::Value::from(0)),
                "the check's probe of {path} is no request"
            );
        }
        writer.finish(&observed)?;
        Ok(())
    }

    #[test]
    fn health_probe_omits_version() -> Result<(), lgwks_std::json::Error> {
        let body: lgwks_std::json::Value = lgwks_std::json::from_str(HEALTH_BODY)?;
        assert!(
            body.get("version").is_none(),
            "the public probe omits version"
        );
        assert_eq!(
            body.get("status").and_then(lgwks_std::json::Value::as_str),
            Some("ok"),
            "the probe says ok"
        );
        Ok(())
    }
}
