//! What one model call costs on one route (larry#692, ADR 0172): the time from the send to the
//! whole reply, over many calls against a loopback gateway. The percentiles are printed and never
//! gated, because they are the host's. Loopback has no TLS, so a handshake's cost is not here.

use std::io::Write as _;
use std::time::Instant;

use lgwks_std::seeded::Seeded;

use super::Sim;
use super::pool::{CALLS, Seen, call, client, gateway};

/// Prints p50 and p99 of the calls and the connections they opened.
#[test]
fn a_hundred_calls_on_one_route_print_their_percentiles() -> Sim {
    let seen = Seen::default();
    let mut samples = Vec::with_capacity(CALLS);
    gateway(usize::MAX, &seen, |base, _| {
        let client = client(base)?;
        let mut seeded = Seeded::from_seed(692);
        for _ in 0..CALLS {
            let started = Instant::now();
            call(&client, &mut seeded)?;
            samples.push(started.elapsed());
        }
        Ok(())
    })?;
    samples.sort_unstable();
    let nearest = |per_cent: usize| {
        let rank = samples.len().saturating_mul(per_cent).div_ceil(100);
        samples.get(rank.saturating_sub(1)).ok_or("no sample")
    };
    let line = format!(
        "{CALLS} model calls on one route: {} connections, whole reply p50 {:?} p99 {:?}\n",
        seen.connections(),
        nearest(50)?,
        nearest(99)?
    );
    std::io::stderr().lock().write_all(line.as_bytes())?;
    assert_eq!(
        seen.requests(),
        CALLS,
        "every call reached the gateway once"
    );
    Ok(())
}
