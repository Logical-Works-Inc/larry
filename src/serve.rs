//! `larry serve`: the HTTP host on lgwks_runtime's app edge (larry#88, ADR 0021),
//! with a bearer key per service tenant (larry#89, ADR 0022), a revoke that
//! lands on SIGHUP and a key cap (larry#210, ADR 0040), over TLS with a
//! certificate (larry#505, ADR 0192) and else on a loopback address only
//! (larry#728, ADR 0188).
//!
//! Larry builds one [`App`] and serves it with `App::serve` or `App::serve_tls`,
//! so the estate's edge owns the framing, the `/t/{tenant}/...` prefix, the body
//! ceiling, the mailboxes, the TLS session and their refusals; Larry owns the
//! routes, the keys, the certificate and key files, the address and the stop
//! (larry#930, ADR 0264). The authenticator does no I/O, so it reads a snapshot
//! of the digests; `reloads` re-reads the store on SIGHUP and swaps it.
//! Without a certificate a bearer key is only ever served inside this host. What
//! the host did is said and counted by `observe` (larry#727, ADR 0189), which
//! `App::observe` tells of every answer the edge writes (larry#504).

mod error;
mod keys;
mod observe;
mod receipts;
mod reloads;
mod requests;
mod submit;
mod tls;
mod watch;
mod workspace;

pub use error::ServeError;

use keys::MAX_TENANT_KEYS;
pub use keys::{issue_key, revoke_key};
use reloads::Reloads;

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::{Arc, RwLock};

use lgwks_runtime::app::{Answered, App, Effect, Method, Principal, RequestHeaders, Tls};
use lgwks_runtime::rt::edge::EdgeStop;
use lgwks_runtime::rt::sync::CancellationToken;
use lgwks_std::hash::Digest;

use crate::executor::{Epoch, ExecError, Ledger, Shelves, admit_name, hold_store, state_ledger};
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
    tls: Option<Tls>,
    /// The store's lock, held for the host's life: `larry restore` is refused while a host
    /// still admits the keys it read (larry#1052).
    hold: File,
}

impl Settings {
    /// Settings from `read` (the process environment in the binary): `LARRY_SERVE_ADDR`
    /// when set, else loopback on port 8787; the certificate and key when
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
        // Held before the keys are read, so no restore lands between the two.
        let hold = hold_store(Path::new(&state)).map_err(ServeError::Store)?;
        let keys = Keys::load(&store_env(&state))?;
        Ok(Self {
            addr,
            keys,
            state,
            tls,
            hold,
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
    /// The state of the store the digests were read from.
    epoch: Epoch,
}

/// The authenticator's one decision: the principal, or the reason the bearer was refused.
#[derive(Debug)]
enum Auth {
    /// The token named its tenant.
    Admitted(Principal),
    /// The request was refused, with the reason a refusal line names.
    Refused(Refusal),
}

impl Keys {
    /// The keys over `digests`, with the fixed unheld digest.
    fn from_digests(digests: BTreeMap<Box<str>, Digest>) -> Self {
        Self {
            digests,
            unheld: lgwks_std::hash::blake3(b"larry serve: no tenant holds this key"),
            epoch: Epoch::default(),
        }
    }

    /// The digests in the store, at most [`MAX_TENANT_KEYS`]. A store past the cap
    /// is refused with its count, never truncated; a count that cannot be read as
    /// `usize` is treated as past the cap.
    fn load(read: &impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        Self::read(&state_ledger(read).map_err(ServeError::Store)?)
    }

    /// The digests in `ledger`, as [`Keys::load`] has them.
    fn read(ledger: &Ledger) -> Result<Self, ServeError> {
        // A key only the log holds could not be told from a copy's.
        ledger.settle_keys().map_err(ServeError::Store)?;
        // Read before the keys, so a change between the two reads as later, never as older.
        let epoch = ledger.key_epoch().map_err(ServeError::Store)?;
        let rows = ledger
            .tenant_keys(MAX_TENANT_KEYS.saturating_add(1))
            .map_err(ServeError::Store)?;
        let observed = match i64::try_from(rows.len()) {
            Ok(observed) => observed,
            Err(_) => {
                return Err(ServeError::KeyCap {
                    count: i64::MAX,
                    cap: MAX_TENANT_KEYS,
                });
            }
        };
        let cap = match usize::try_from(MAX_TENANT_KEYS) {
            Ok(cap) => cap,
            Err(_) => {
                return Err(ServeError::KeyCap {
                    count: observed,
                    cap: MAX_TENANT_KEYS,
                });
            }
        };
        // The store's own count is the ceiling's unit, so the compare needs no conversion: a store
        // past the cap is refused with the count it holds, never truncated.
        let count = ledger.tenant_key_count().map_err(ServeError::Store)?;
        if rows.len() > cap || count > i64::from(MAX_TENANT_KEYS) {
            return Err(ServeError::KeyCap {
                count: count.max(observed),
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
        Ok(Self {
            epoch,
            ..Self::from_digests(digests)
        })
    }

    /// Whether `tenant` holds a key and the digest it is compared with: its own, or the
    /// fixed unheld digest, so every tenant pays one map lookup and one constant-time compare.
    fn expected(&self, tenant: &str) -> (bool, &Digest) {
        match self.digests.get(tenant) {
            Some(digest) => (true, digest),
            None => (false, &self.unheld),
        }
    }

    /// The authenticator's decision for `tenant` and `bearer`. One map lookup yields both the
    /// expected digest and whether the tenant is keyed, so admission and refusal classification
    /// cannot see different snapshots. A name spelling the nil or max UUID is refused whatever
    /// the store holds for it (larry#480).
    fn authenticate(&self, tenant: &str, bearer: Option<&str>) -> Auth {
        let (keyed, expected) = self.expected(tenant);
        let matched = match bearer {
            Some(token) => lgwks_std::hash::blake3(token.as_bytes()).ct_eq(expected),
            None => false,
        };
        if matched
            && keyed
            && admit_name(tenant).is_ok()
            && let Some(who) = Principal::new(tenant)
        {
            return Auth::Admitted(who);
        }
        Auth::Refused(Refusal::of(keyed, bearer.is_some()))
    }

    /// Whether the token admits `tenant`, for the direct unit checks.
    #[cfg(test)]
    fn admit(&self, tenant: &str, token: &str) -> Option<Principal> {
        match self.authenticate(tenant, Some(token)) {
            Auth::Admitted(who) => Some(who),
            Auth::Refused(_) => None,
        }
    }
}

/// The edge's one-snapshot authentication decision. A poisoned snapshot admits no
/// one and classifies as no key held, so a panicked writer fails closed.
fn authenticate(snapshot: &RwLock<Keys>, tenant: &str, bearer: Option<&str>) -> Auth {
    match snapshot.read() {
        Ok(keys) => keys.authenticate(tenant, bearer),
        Err(std::sync::PoisonError { .. }) => Auth::Refused(Refusal::NoKeyHeld),
    }
}

/// Admits no one from here on: a reload may first wait for the store. A poisoned snapshot already
/// admits no one.
fn forget(snapshot: &RwLock<Keys>) {
    if let Ok(mut current) = snapshot.write() {
        *current = Keys::from_digests(BTreeMap::new());
    }
}

/// Re-reads the store and swaps the snapshot, returning how many tenants hold a
/// key now. A store that cannot be read, or is past the cap, swaps in no keys and
/// returns its cause: the reload fails closed.
fn reload(snapshot: &RwLock<Keys>, state: &str) -> Result<usize, ServeError> {
    // Shelves of its own: a later SIGHUP waits for this read, so it waits no minute.
    let read = Ledger::open_shelved(&Shelves::of_host(), Path::new(state))
        .map_err(ServeError::Store)
        .and_then(|ledger| Keys::read(&ledger));
    let (keys, outcome) = match read {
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
            };
            vec![Effect::reply(200, body)]
        }
    };
    App::new(APP_NAME)
        .observe(move |answered: &Answered<'_>| edge.heard(&Heard::from(answered)))
        .authenticate(move |tenant: &str, headers: &RequestHeaders<'_>| {
            let bearer = headers.bearer();
            match authenticate(&snapshot, tenant, bearer) {
                Auth::Admitted(who) => Some(who),
                Auth::Refused(why) => {
                    refusals.refused(tenant, why);
                    None
                }
            }
        })
        .route_as(Method::GET, HEALTH_PATH, handler(Route::Health))
        .route_as(Method::GET, WHOAMI_PATH, handler(Route::Whoami))
        .route_as(Method::GET, METRICS_PATH, handler(Route::Metrics))
}

/// Why the signal watcher woke the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// The operator's SIGHUP.
    Reload,
    /// The time to look at the store.
    Look,
}

/// The signals `larry serve` watches, registered before the serving line is
/// written, so a stop sent as soon as it is read is never the default action.
/// SIGHUP re-reads the key store.
#[cfg(unix)]
pub struct Signals {
    /// SIGTERM: the orchestrator's stop.
    terminate: lgwks_runtime::rt::signal::unix::Signal,
    /// SIGINT: an operator's Ctrl-C.
    interrupt: lgwks_runtime::rt::signal::unix::Signal,
    /// SIGHUP: the operator's reload after `larry serve revoke`.
    hangup: lgwks_runtime::rt::signal::unix::Signal,
}

#[cfg(unix)]
impl std::fmt::Debug for Signals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signals { terminate, interrupt, hangup }")
    }
}

#[cfg(unix)]
impl Signals {
    /// Register the three handlers on the process driver.
    fn register() -> Result<Self, ServeError> {
        use lgwks_runtime::rt::signal::unix::{SignalKind, signal};
        Ok(Self {
            terminate: signal(SignalKind::terminate()).map_err(ServeError::Signal)?,
            interrupt: signal(SignalKind::interrupt()).map_err(ServeError::Signal)?,
            hangup: signal(SignalKind::hangup()).map_err(ServeError::Signal)?,
        })
    }

    /// Run `on_wake` on each SIGHUP and every [`watch::STORE_WATCH`] until SIGTERM, SIGINT or
    /// `done`, which the edge cancels once it stopped by itself.
    fn wait(mut self, done: &CancellationToken, mut on_wake: impl FnMut(Wake)) {
        // The runtime moved both off the crate root (crates#1016).
        lgwks_runtime::rt::runtime::block_on(async move {
            let mut serving = true;
            let mut looks = lgwks_runtime::rt::time::interval(watch::STORE_WATCH);
            while serving {
                lgwks_runtime::rt::select! {
                    _ = self.terminate.recv() => serving = false,
                    _ = self.interrupt.recv() => serving = false,
                    // A closed SIGHUP stream yields None: the pattern then disables this arm, so no reload loops.
                    Some(()) = self.hangup.recv() => on_wake(Wake::Reload),
                    _ = looks.tick() => on_wake(Wake::Look),
                    () = done.cancelled() => serving = false,
                }
            }
        });
    }
}

/// Ctrl-C, the one stop signal Windows sends. It has no SIGHUP, so a revoke takes effect there at the
/// next start; the look at the store is as elsewhere.
#[cfg(windows)]
#[derive(Debug)]
#[non_exhaustive]
pub struct Signals {
    /// The console's Ctrl-C.
    interrupt: lgwks_runtime::rt::signal::windows::CtrlC,
}

#[cfg(windows)]
impl Signals {
    /// Register the handler on the process driver.
    fn register() -> Result<Self, ServeError> {
        Ok(Self {
            interrupt: lgwks_runtime::rt::signal::windows::ctrl_c().map_err(ServeError::Signal)?,
        })
    }

    /// Run `on_wake` every [`watch::STORE_WATCH`] until Ctrl-C, or `done` once the edge stopped by itself.
    fn wait(mut self, done: &CancellationToken, mut on_wake: impl FnMut(Wake)) {
        lgwks_runtime::rt::runtime::block_on(async move {
            let mut serving = true;
            let mut looks = lgwks_runtime::rt::time::interval(watch::STORE_WATCH);
            while serving {
                lgwks_runtime::rt::select! {
                    _ = self.interrupt.recv() => serving = false,
                    _ = looks.tick() => on_wake(Wake::Look),
                    () = done.cancelled() => serving = false,
                }
            }
        });
    }
}

/// Registers the stop and reload signals; the binary calls it inside its runtime's block_on
/// before [`run`] binds, so a stop read during startup is never the default action.
pub fn register_signals() -> Result<Signals, ServeError> {
    Signals::register()
}

/// `larry serve`: bind, `announce` the origin clients reach and how many tenants hold a key,
/// then serve until SIGTERM or SIGINT and drain, submitted runs included; runs and receipt
/// reads use `env`. Each SIGHUP, and an older copy put in the store's place, re-reads the key
/// store and prints one reload line. A read that failed for a passing cause is tried again until it
/// does, and says so once ([`reloads`], larry#1085). Each
/// refused bearer, answered route and other answer of the edge, submits and receipt asks
/// among them, prints one event line; each SIGHUP and the stop print the request totals. With
/// a certificate the origin is `https`, and the estate's edge ends TLS (larry#930, ADR 0264).
///
/// The signal watcher is a scoped thread the scope joins before this returns. The thread that
/// reads the keys is left behind when a read is under way, so a stop waits for no store. The
/// line writer is joined too, unless its reader has stopped reading, when the process
/// exit ends it.
///
/// # Errors
///
/// [`ServeError::Bind`], [`ServeError::Signal`], [`ServeError::Announce`] from
/// `announce`, [`ServeError::Watcher`] when the watcher or the reader of the keys panicked, [`ServeError::Writer`]
/// when the line writer cannot start or panicked, or [`ServeError::Host`] from the
/// edge.
pub fn run(
    settings: Settings,
    env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    announce: impl FnOnce(&str, usize) -> io::Result<()>,
    signals: Signals,
) -> Result<(), ServeError> {
    let bind_error = |cause| ServeError::Bind {
        addr: settings.addr,
        cause,
    };
    let listener = TcpListener::bind(settings.addr).map_err(bind_error)?;
    let local = listener.local_addr().map_err(bind_error)?;
    let scheme = tls::scheme(&settings.tls);
    announce(&format!("{scheme}://{local}"), settings.keys.digests.len())
        .map_err(ServeError::Announce)?;
    let state = settings.state;
    let tls = settings.tls;
    let held = settings.hold;
    let snapshot = Arc::new(RwLock::new(settings.keys));
    let (observed, writer) = observe::start()?;
    let app = submit::mount(app(Arc::clone(&snapshot), &observed), env, &observed);
    let stop = EdgeStop::new();
    let done = CancellationToken::new();
    let closing = CancellationToken::new();
    let reloads = Reloads::start(&state, &snapshot, &observed)?;
    let served = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            signals.wait(&done, |wake| {
                if !reloads.wake(wake) {
                    done.cancel();
                }
            });
            closing.cancel();
            stop.stop();
        });
        let served = match tls {
            Some(ref tls) => app.serve_tls(listener, tls, &stop),
            None => app.serve(listener, &stop),
        }
        .map_err(ServeError::Host);
        closing.cancel();
        done.cancel();
        watcher.join().map_err(|panic| ServeError::Watcher {
            cause: crate::panic_text(&*panic),
        })?;
        served
    });
    // The edge returned, so its observer has heard every answer.
    observed.totals();
    let read = reloads.finish();
    let written = writer.finish(&observed);
    drop(held);
    served.and(read).and(written)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::hint::black_box;
    use std::sync::{Arc, RwLock};

    use lgwks_std::seeded::Seeded;

    use super::default_addr;
    use super::keys::check_tenant;
    use super::{
        ADDR_VAR, Auth, HEALTH_BODY, Keys, ServeError, Settings, app, authenticate, observe,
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

    /// Every system: a host that is told of no signal still looks at its store, so an older copy put
    /// in its place ends the keys it lacks (larry#1052, ADR 0269).
    #[test]
    fn a_waiting_host_looks_at_its_store_on_every_system() -> Result<(), Box<dyn Error>> {
        let signals = lgwks_runtime::rt::runtime::block_on(async { super::register_signals() })?;
        let done = super::CancellationToken::new();
        let mut looks = 0_u8;
        signals.wait(&done, |wake| {
            assert_eq!(wake, super::Wake::Look);
            looks = looks.saturating_add(1);
            if looks == 2 {
                done.cancel();
            }
        });
        assert_eq!(looks, 2, "the look repeats");
        Ok(())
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

    /// The authenticator returns one typed decision for admission and each refusal (larry#965).
    #[test]
    fn auth_returns_typed_decision_for_admit_and_each_refusal() {
        let keys = keys_for(&["alpha"]);
        assert!(matches!(
            keys.authenticate("alpha", Some("lk_alpha")),
            Auth::Admitted(ref who) if who.as_str() == "alpha"
        ));
        for (tenant, bearer, why) in [
            ("alpha", None, observe::Refusal::MissingBearer),
            ("alpha", Some("lk_wrong"), observe::Refusal::WrongKey),
            ("beta", Some("lk_alpha"), observe::Refusal::NoKeyHeld),
            ("beta", None, observe::Refusal::NoKeyHeld),
        ] {
            assert!(
                matches!(
                    keys.authenticate(tenant, bearer),
                    Auth::Refused(refusal) if refusal == why
                ),
                "{tenant} {bearer:?} -> {why:?}"
            );
        }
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
                let (keyed, expected) = keys.expected(&stranger);
                assert!(
                    !keyed && std::ptr::eq(expected, &raw const keys.unheld),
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
                let (keyed, expected) = keys.expected(known);
                assert!(
                    keyed && std::ptr::eq(expected, stored),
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
        let refused = authenticate(&snapshot, "alpha", Some("lk_alpha"));
        assert!(
            matches!(refused, Auth::Refused(observe::Refusal::NoKeyHeld)),
            "a poisoned snapshot refuses even the right key as no key held: {refused:?}"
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
