//! The answers the app edge wrote, counted by route template and status, with the
//! time each took (larry#504). `observe` keeps one of these for the host and one
//! for each tenant.

use std::collections::BTreeMap;
use std::time::Duration;

use lgwks_std::json::{Value, json};

/// The upper bound of each latency bucket, in microseconds. An answer that took
/// longer than the last one is in a bucket with no bound.
const BOUNDS_MICROS: [u64; 16] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000,
    1_000_000, 2_500_000, 5_000_000, 10_000_000,
];

/// Counted answers.
#[derive(Debug, Default)]
pub(super) struct Requests {
    /// Answers by route label and status. Both come from closed sets, the labels
    /// from the app's routes and the statuses from the edge, so this stays small.
    by_route: BTreeMap<&'static str, BTreeMap<u16, u64>>,
    /// Answers that took at most each bound and longer than the bound before it.
    within: [u64; BOUNDS_MICROS.len()],
    /// Answers that took longer than the last bound.
    over: u64,
    /// The time of every answer together.
    time: Duration,
}

impl Requests {
    /// Counts one answer of `route` with `status` that took `elapsed`.
    pub(super) fn record(&mut self, route: &'static str, status: u16, elapsed: Duration) {
        let statuses = self.by_route.entry(route).or_default();
        let count = statuses.entry(status).or_default();
        *count = count.saturating_add(1);
        let slot = BOUNDS_MICROS
            .iter()
            .position(|&bound| elapsed <= Duration::from_micros(bound));
        let held = match slot.and_then(|at| self.within.get_mut(at)) {
            Some(held) => held,
            None => &mut self.over,
        };
        *held = held.saturating_add(1);
        self.time = self.time.saturating_add(elapsed);
    }

    /// The answers counted.
    fn count(&self) -> u64 {
        self.within
            .iter()
            .fold(self.over, |sum, &held| sum.saturating_add(held))
    }

    /// The smallest bound, in microseconds, that `per_cent` of the answers were
    /// written within (nearest rank). `None` with no answer, and when that rank
    /// took longer than the last bound.
    fn percentile(&self, per_cent: u64) -> Option<u64> {
        let rank = self.count().saturating_mul(per_cent).div_ceil(100).max(1);
        let mut seen = 0_u64;
        BOUNDS_MICROS
            .iter()
            .zip(&self.within)
            .find_map(|(&bound, &held)| {
                seen = seen.saturating_add(held);
                (seen >= rank).then_some(bound)
            })
    }

    /// `requests_total`: each route label's answers by status.
    pub(super) fn total(&self) -> Value {
        json!(self.by_route)
    }

    /// `request_seconds`: the count, the sum, the cumulative buckets and the p50,
    /// p95 and p99 they give, each the upper bound of the bucket its rank is in.
    pub(super) fn seconds(&self) -> Value {
        let seconds = |micros: u64| Duration::from_micros(micros).as_secs_f64();
        let mut seen = 0_u64;
        let mut buckets: Vec<Value> = BOUNDS_MICROS
            .iter()
            .zip(&self.within)
            .map(|(&bound, &held)| {
                seen = seen.saturating_add(held);
                json!({ "le": seconds(bound), "count": seen })
            })
            .collect();
        buckets.push(json!({ "le": "+Inf", "count": self.count() }));
        json!({
            "count": self.count(),
            "sum": self.time.as_secs_f64(),
            "buckets": buckets,
            "p50": self.percentile(50).map(seconds),
            "p95": self.percentile(95).map(seconds),
            "p99": self.percentile(99).map(seconds),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::time::Duration;

    use lgwks_std::hash::Hasher;
    use lgwks_std::json::{Value, json};
    use lgwks_std::seeded::Seeded;

    use super::{BOUNDS_MICROS, Requests};

    /// The route labels and statuses the sim draws from.
    const ANSWERS: [(&str, u16); 5] = [
        ("/healthz", 200),
        ("/whoami", 401),
        ("unmatched", 404),
        ("/whoami", 413),
        ("/metrics", 200),
    ];

    /// The member `name` of `body`.
    fn at<'body>(body: &'body Value, name: &str) -> Result<&'body Value, Box<dyn Error>> {
        Ok(body
            .get(name)
            .ok_or_else(|| format!("no {name} in {body}"))?)
    }

    /// The bucket at `index` of a `request_seconds` body.
    fn bucket(body: &Value, index: usize) -> Result<&Value, Box<dyn Error>> {
        Ok(at(body, "buckets")?.get(index).ok_or("a bucket")?)
    }

    /// The bound a reference nearest rank over the sorted samples falls in.
    fn reference_percentile(sorted: &[u64], per_cent: usize) -> Option<f64> {
        let rank = sorted.len().saturating_mul(per_cent).div_ceil(100).max(1);
        let sample = *sorted.get(rank.saturating_sub(1))?;
        let bound = BOUNDS_MICROS.iter().find(|&&bound| sample <= bound)?;
        Some(Duration::from_micros(*bound).as_secs_f64())
    }

    /// One pass: a seeded run of answers, some on a bound, one past it and some
    /// past the last, checked against counts made from the samples themselves.
    fn run_pass(seed: u64) -> Result<String, Box<dyn Error>> {
        let mut rng = Seeded::from_seed(seed);
        let mut counted = Requests::default();
        let mut samples = Vec::new();
        let mut routes = std::collections::BTreeMap::<&str, u64>::new();
        let answers = rng.index(400)?.saturating_add(1);
        for _ in 0..answers {
            let (route, status) = *ANSWERS.get(rng.index(ANSWERS.len())?).ok_or("an answer")?;
            let bound = *BOUNDS_MICROS
                .get(rng.index(BOUNDS_MICROS.len())?)
                .ok_or("a bound")?;
            let micros = match rng.index(3)? {
                0 => bound,
                1 => bound.saturating_add(1),
                _ => u64::try_from(rng.index(2_000)?)?,
            };
            counted.record(route, status, Duration::from_micros(micros));
            samples.push(micros);
            let key = routes.entry(route).or_default();
            *key = key.saturating_add(1);
        }
        samples.sort_unstable();
        let seconds = counted.seconds();
        let total = counted.total();
        assert_eq!(
            at(&seconds, "count")?.as_u64(),
            Some(u64::try_from(answers)?),
            "seed {seed:#x}: every answer is counted"
        );
        for (index, &bound) in BOUNDS_MICROS.iter().enumerate() {
            let within = samples.iter().filter(|&&sample| sample <= bound).count();
            assert_eq!(
                bucket(&seconds, index)?,
                &json!({
                    "le": Duration::from_micros(bound).as_secs_f64(),
                    "count": within,
                }),
                "seed {seed:#x}: bucket {index} is cumulative and holds its bound"
            );
        }
        assert_eq!(
            bucket(&seconds, BOUNDS_MICROS.len())?,
            &json!({ "le": "+Inf", "count": answers }),
            "seed {seed:#x}: the last bucket holds every answer"
        );
        for (name, per_cent) in [("p50", 50), ("p95", 95), ("p99", 99)] {
            assert_eq!(
                at(&seconds, name)?.as_f64(),
                reference_percentile(&samples, per_cent),
                "seed {seed:#x}: {name} over {samples:?}"
            );
        }
        let sum = Duration::from_micros(samples.iter().sum());
        assert_eq!(
            at(&seconds, "sum")?.as_f64(),
            Some(sum.as_secs_f64()),
            "seed {seed:#x}: the sum of the times"
        );
        let by_route = total.as_object().ok_or("routes")?;
        assert_eq!(by_route.len(), routes.len(), "seed {seed:#x}: {total}");
        for (route, wanted) in routes {
            let statuses = by_route
                .get(route)
                .and_then(Value::as_object)
                .ok_or("a counted route")?;
            let held: u64 = statuses.values().filter_map(Value::as_u64).sum();
            assert_eq!(held, wanted, "seed {seed:#x}: {route}: {total}");
        }
        let mut trace = Hasher::new();
        trace.write_framed(seconds.to_string().as_bytes());
        trace.write_framed(total.to_string().as_bytes());
        Ok(lgwks_std::hex::encode(trace.finalize().as_bytes()))
    }

    #[test]
    fn sim_the_histogram_is_the_reference_over_the_samples_for_every_seed()
    -> Result<(), Box<dyn Error>> {
        for seed in 0..512_u64 {
            assert_eq!(
                run_pass(seed)?,
                run_pass(seed)?,
                "seed {seed:#x}: the same seed gives the same trace"
            );
        }
        Ok(())
    }

    #[test]
    fn no_answer_and_a_slow_one_have_no_percentile() -> Result<(), Box<dyn Error>> {
        let mut counted = Requests::default();
        let empty = counted.seconds();
        for name in ["p50", "p95", "p99"] {
            assert_eq!(at(&empty, name)?, &Value::Null, "no answer: {empty}");
        }
        assert_eq!(counted.total(), json!({}), "no route is named");
        counted.record("/whoami", 200, Duration::from_secs(11));
        let slow = counted.seconds();
        assert_eq!(
            at(&slow, "p99")?,
            &Value::Null,
            "past the last bound there is none: {slow}"
        );
        assert_eq!(at(&slow, "count")?, &json!(1), "it is still counted");
        Ok(())
    }
}
