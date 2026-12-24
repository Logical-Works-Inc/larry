//! Which addresses a model call may dial, and who answers its route's name (larry#510, ADR
//! 0170). `lgwks_std::http` resolves once for each request and dials only that answer, so the
//! answer judged here is the one connected to: no second lookup exists for a rebinding name to
//! change. A judged or answered call takes no proxy, because a proxy resolves the name itself.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::sync::Arc;

use lgwks_std::http::{Options, Proxy};

use super::ModelError;
use super::route_transport::is_public_address;

/// The variable that answers route names from a table in place of the system resolver.
pub(super) const RESOLVE_VARIABLE: &str = "LARRY_MODEL_RESOLVE";
/// Most `host=address` pairs the table holds.
const MAX_PAIRS: usize = 64;

/// Who answers a host name in place of the system resolver.
pub(super) type Lookup = Arc<dyn Fn(&str) -> io::Result<Vec<IpAddr>> + Send + Sync>;

/// How one client's calls choose the addresses they dial.
#[derive(Clone, Default)]
pub(super) struct Dialling {
    /// Whether every answer must be a public address: a remote door's stored route.
    public_only: bool,
    /// The table, or a simulation, that answers names.
    lookup: Option<Lookup>,
}

impl Dialling {
    /// Unjudged dialling whose names `lookup` answers, the system resolver when `None`.
    pub(super) fn answered_by(lookup: Option<Lookup>) -> Self {
        Self {
            public_only: false,
            lookup,
        }
    }

    /// Sets whether every dialled address must be public.
    pub(super) fn require_public(&mut self, public_only: bool) {
        self.public_only = public_only;
    }

    /// Whether every dialled address must be public.
    #[cfg(all(test, unix))]
    pub(super) const fn is_public_only(&self) -> bool {
        self.public_only
    }

    /// `options` for one call to `base_url`, with the rule and the lookup this client holds. A
    /// call with neither leaves through the proxy the environment names: lgwks_std 6 dials
    /// direct unless asked (crates#1169), and an operator behind a proxy needs it (larry#930).
    pub(super) fn applied(&self, base_url: &str, mut options: Options) -> Options {
        let mut judged = false;
        if self.public_only {
            options = options.address_rule(is_public_address);
            judged = true;
        }
        // A plaintext route is loopback by its written name (larry#588): no table moves it
        // off this host.
        if let Some(lookup) = self
            .lookup
            .as_ref()
            .filter(|_| base_url.starts_with("https://"))
        {
            let lookup = Arc::clone(lookup);
            options = options.lookup(move |host| lookup(host));
            judged = true;
        }
        if judged {
            options
        } else {
            options.proxy(Proxy::Environment)
        }
    }
}

impl fmt::Debug for Dialling {
    /// Says which settings are present; a closure has nothing else to show.
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Dialling")
            .field("public_only", &self.public_only)
            .field("lookup", &self.lookup.is_some())
            .finish()
    }
}

/// The lookup `text` declares: comma-separated `host=address` pairs, at most [`MAX_PAIRS`],
/// a repeated host answering every address it names. A host the table lacks does not resolve.
///
/// # Errors
///
/// [`ModelError::BadResolve`] naming the first pair, counted from one, that is not a host,
/// an equals sign and an address, or that is past the bound.
pub(super) fn table(text: &str) -> Result<Lookup, ModelError> {
    let mut names: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
    for (index, pair) in text.split(',').enumerate() {
        let refused = ModelError::BadResolve {
            pair: index.saturating_add(1),
        };
        let Some((host, address)) = pair.split_once('=') else {
            return Err(refused);
        };
        let Ok(address) = address.parse::<IpAddr>() else {
            return Err(refused);
        };
        if index >= MAX_PAIRS || host.is_empty() {
            return Err(refused);
        }
        names
            .entry(host.to_ascii_lowercase())
            .or_default()
            .push(address);
    }
    Ok(Arc::new(move |host: &str| {
        match names.get(&host.to_ascii_lowercase()) {
            Some(answers) => Ok(answers.clone()),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "LARRY_MODEL_RESOLVE does not name this host",
            )),
        }
    }))
}

#[cfg(test)]
#[path = "sim_destination.rs"]
mod sim;
