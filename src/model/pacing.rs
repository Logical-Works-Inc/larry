//! When a refused call is sent again (larry#509, ADR 0157): the wait between two attempts,
//! and the gateway's `Retry-After` read as RFC 9110 10.2.3 defines it. What may be sent
//! again at all is `client::is_retryable`, never this module.

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use lgwks_std::retry::RetryPolicy;
use lgwks_std::seeded::Seeded;
use lgwks_std::time::calendar::civil_from_days;
use lgwks_std::time::parse_rfc3339;

use super::ModelError;

/// The longest wait a gateway's `Retry-After` is read as: one day, the ceiling a task's own
/// deadline has. A larger or overflowing value is read as this.
const MAX_RETRY_AFTER_SECS: u64 = 86_400;
/// The longest `HTTP-date`: `Wednesday, 06-Nov-94 08:49:37 GMT`.
const MAX_DATE_BYTES: usize = 33;
/// Seconds in one day.
const DAY_SECS: u64 = 86_400;
/// How far ahead a two-digit year may be before it names the century before (RFC 9110 5.6.7).
const YEARS_AHEAD: i64 = 50;
/// The `day-name` of IMF-fixdate and asctime-date.
const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
/// The `day-name-l` of rfc850-date.
const LONG_DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
/// The `month` names, January first.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// One client's jitter stream. A seeded client draws full jitter from the estate stream its
/// run names, so one seed replays one wait sequence and two runs refused at once come back
/// apart; an unseeded one waits the policy's own backoff.
#[derive(Debug)]
pub(super) struct Jitter {
    /// The run's stream, absent for a client no run named.
    stream: Option<Mutex<Seeded>>,
}

impl Jitter {
    /// No stream: the backoff is the policy's and a gateway's hint is only a floor.
    pub(super) const fn none() -> Self {
        Self { stream: None }
    }

    /// The stream of the run `run` calling `route` for `tenant`.
    pub(super) fn seeded(tenant: &str, route: &str, run: &str) -> Self {
        Self {
            stream: Some(Mutex::new(Seeded::from_seed(seed(tenant, route, run)))),
        }
    }

    /// The wait before retry `retry_index` (zero follows the first failure), where `hint` is
    /// the gateway's `Retry-After`. A hint is a floor, never shortened. A seeded client draws
    /// its backoff uniformly from zero to the policy's capped value and adds it on top of the
    /// hint, so clients told the same wait do not all return at its end.
    pub(super) fn wait(
        &self,
        policy: RetryPolicy,
        retry_index: u32,
        hint: Option<Duration>,
    ) -> Result<Duration, ModelError> {
        let Some(stream) = self.stream.as_ref() else {
            let backoff = policy.delay(retry_index, 0);
            return Ok(match hint {
                Some(floor) => backoff.max(floor),
                None => backoff,
            });
        };
        let entropy = stream
            .lock()
            .map_err(|cause| ModelError::JitterUnavailable {
                reason: cause.to_string(),
            })?
            .next_u64();
        let spread = policy.delay(retry_index, entropy);
        Ok(match hint {
            Some(floor) => floor.saturating_add(spread),
            None => spread,
        })
    }
}

/// One seed for a run over a tenant's route. The parts are separated by a byte none of them
/// holds, so no two triples read as one.
fn seed(tenant: &str, route: &str, run: &str) -> u64 {
    let mut hasher = lgwks_std::hash::Hasher::new();
    for part in [tenant, route, run] {
        hasher.update(part.as_bytes());
        hasher.update(&[0]);
    }
    let bytes = *hasher.finalize().as_bytes();
    u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// The whole seconds a `Retry-After` value asks for, read at `now` (elapsed since the Unix
/// epoch, the caller's injected clock) and at most one day: `delay-seconds`, or an
/// `HTTP-date`, where a date already past is zero and a part of a second counts as one.
/// `None` for a value that is neither, so the backoff decides.
pub(super) fn retry_after(value: &str, now: Duration) -> Option<u64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        // All digits, so the one parse failure is a number past `u64`: the bound.
        return Some(match value.parse::<u64>() {
            Ok(seconds) => seconds.min(MAX_RETRY_AFTER_SECS),
            Err(_past_u64) => MAX_RETRY_AFTER_SECS,
        });
    }
    let ahead = http_date(value, now)?.saturating_sub(now);
    let part = u64::from(ahead.subsec_nanos() > 0);
    Some(
        ahead
            .as_secs()
            .saturating_add(part)
            .min(MAX_RETRY_AFTER_SECS),
    )
}

/// An `HTTP-date` in any of its three forms (RFC 9110 5.6.7), as elapsed time since the Unix
/// epoch; a date before the epoch is the epoch. `now` places an rfc850-date's two-digit year.
/// The calendar is the estate's: `lgwks_std::time` refuses a day its month does not have.
fn http_date(text: &str, now: Duration) -> Option<Duration> {
    if text.len() > MAX_DATE_BYTES {
        return None;
    }
    let words: Vec<&str> = text.split(' ').collect();
    let (day, month, year, time) = match *words.as_slice() {
        // IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`.
        [name, day, month, year, time, "GMT"] if DAYS.contains(&name.strip_suffix(',')?) => {
            (number(day, 2)?, month, number(year, 4)?, time)
        }
        // rfc850-date: `Sunday, 06-Nov-94 08:49:37 GMT`.
        [name, date, time, "GMT"] if LONG_DAYS.contains(&name.strip_suffix(',')?) => {
            let mut parts = date.split('-');
            let (day, month, year) = (parts.next()?, parts.next()?, parts.next()?);
            if parts.next().is_some() {
                return None;
            }
            let year = full_year(number(year, 2)?, now)?;
            (number(day, 2)?, month, year, time)
        }
        // asctime-date: `Sun Nov  6 08:49:37 1994`, a one-digit day after two spaces.
        [name, month, "", day, time, year] if DAYS.contains(&name) => {
            (number(day, 1)?, month, number(year, 4)?, time)
        }
        [name, month, day, time, year] if DAYS.contains(&name) => {
            (number(day, 2)?, month, number(year, 4)?, time)
        }
        _ => return None,
    };
    let month = (1_u32..)
        .zip(MONTHS)
        .find_map(|(order, name)| (name == month).then_some(order))?;
    // `time-of-day` is exactly `hh:mm:ss`; anything longer would read as a fraction or zone.
    if time.len() != 8 {
        return None;
    }
    let stamp = format!("{year:04}-{month:02}-{day:02}T{time}Z");
    let Ok(at) = parse_rfc3339(&stamp) else {
        return None;
    };
    Some(match at.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => since,
        Err(_before_the_epoch) => Duration::ZERO,
    })
}

/// `text` as a number of exactly `width` ASCII digits.
fn number(text: &str, width: usize) -> Option<i64> {
    if text.len() != width {
        return None;
    }
    text.bytes().try_fold(0_i64, |total, byte| {
        byte.is_ascii_digit().then(|| {
            total
                .saturating_mul(10)
                .saturating_add(i64::from(byte.saturating_sub(b'0')))
        })
    })
}

/// The year an rfc850-date's two digits name at `now`: the one in this century, unless that
/// is more than fifty years ahead (then the one before), or the next century's is within
/// fifty years (RFC 9110 5.6.7).
fn full_year(two: i64, now: Duration) -> Option<i64> {
    let Ok(days) = i64::try_from(now.as_secs().div_euclid(DAY_SECS)) else {
        return None;
    };
    let (this_year, _, _) = civil_from_days(days);
    let latest = this_year.saturating_add(YEARS_AHEAD);
    let here = this_year
        .saturating_sub(this_year.rem_euclid(100))
        .saturating_add(two);
    let next = here.saturating_add(100);
    Some(if here > latest {
        here.saturating_sub(100)
    } else if next <= latest {
        next
    } else {
        here
    })
}

#[cfg(test)]
#[path = "sim_pacing.rs"]
mod sim;
