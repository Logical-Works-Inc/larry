//! The tenant-route budget model clients spend from (larry#204, larry#672): the
//! arithmetic and the refusals live here, and a [`Book`] keeps the numbers.
//! The executor's book is its ledger, so every door of one state directory
//! spends from one budget; a client with no store keeps its book in memory.
//! Split from the completion client so the client stays under the size law.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::ModelError;

/// Most distinct keys one budget bound holds: per process in memory, per tenant
/// in the store.
pub(crate) const MAX_KEYS: usize = 256;

/// The budget every client of one book spends from.
///
/// Each key holds what its tenant-route settled and what its calls in flight
/// still hold: `before` reserves the call's request size as pending tokens
/// (and the priced micros) in the same update that checks the budgets, and
/// `record` settles that reservation to the usage the call reports, releasing
/// it whole on a failed call. A check without the hold would admit every call
/// in flight before any of them records, spending N times past the budget.
pub(crate) struct Limiter {
    /// Where the budgets are kept.
    book: Box<dyn Book>,
}

/// What one tenant-route key settled and still holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Budget {
    /// Reported tokens settled by answered calls.
    pub(crate) spent_tokens: u64,
    /// Reported micro-dollars settled by answered calls.
    pub(crate) spent_micros: u64,
    /// Request sizes held by calls the gateway has not answered yet.
    pub(crate) pending_tokens: u64,
    /// Their priced micro-dollar hold.
    pub(crate) pending_micros: u64,
}

/// One change to a key's budget. Its refusal leaves the book as it was.
pub(crate) type Change<'change> = &'change dyn Fn(Budget) -> Result<Budget, ModelError>;

/// Where tenant-route budgets are kept.
pub(crate) trait Book: Send + Sync {
    /// Applies `change` to the budget of `tenant` and `route`, empty for a new
    /// key, and keeps its answer, with no other update between the read and the
    /// write. A new key past the bound is [`ModelError::LimiterFull`].
    fn update(&self, tenant: &str, route: &str, change: Change<'_>) -> Result<(), ModelError>;
}

/// The book of a client with no store: gone with its process.
#[derive(Default)]
struct Memory(Mutex<BTreeMap<(String, String), Budget>>);

impl Book for Memory {
    fn update(&self, tenant: &str, route: &str, change: Change<'_>) -> Result<(), ModelError> {
        let mut entries = self
            .0
            .lock()
            .map_err(|cause| ModelError::BudgetUnavailable {
                reason: cause.to_string(),
            })?;
        let key = (tenant.to_owned(), route.to_owned());
        let usage = match entries.get(&key) {
            Some(usage) => *usage,
            None if entries.len() < MAX_KEYS => Budget::default(),
            None => return Err(ModelError::LimiterFull { limit: MAX_KEYS }),
        };
        let next = change(usage)?;
        entries.insert(key, next);
        Ok(())
    }
}

impl Limiter {
    /// A limiter whose book lives and dies with this process.
    pub(crate) fn new() -> Arc<Self> {
        Self::over(Box::new(Memory::default()))
    }

    /// A limiter over `book`.
    pub(crate) fn over(book: Box<dyn Book>) -> Arc<Self> {
        Arc::new(Self { book })
    }

    /// Reserve a call already over either configured budget, before any HTTP
    /// work: the call's `reserve_tokens` (its request size) and
    /// `reserve_micros` (priced from the route's table) join the key's pending
    /// hold in the same update that checks spent plus pending against both
    /// budgets, so calls in flight never admit past what the budgets allow.
    pub(crate) fn before(
        &self,
        tenant: &str,
        route: &str,
        token_limit: u64,
        micro_limit: u64,
        reserve_tokens: u64,
        reserve_micros: u64,
    ) -> Result<(), ModelError> {
        self.book.update(tenant, route, &|mut usage| {
            if usage.spent_tokens.saturating_add(usage.pending_tokens) >= token_limit {
                return Err(ModelError::BudgetExceeded {
                    tokens: usage.spent_tokens,
                    limit: token_limit,
                });
            }
            if usage.spent_micros.saturating_add(usage.pending_micros) >= micro_limit {
                return Err(ModelError::MoneyBudgetExceeded {
                    micros: usage.spent_micros,
                    limit: micro_limit,
                });
            }
            usage.pending_tokens = usage.pending_tokens.saturating_add(reserve_tokens);
            usage.pending_micros = usage.pending_micros.saturating_add(reserve_micros);
            Ok(usage)
        })
    }

    /// Settle a call `before` admitted: release its `reserve_tokens` and
    /// `reserve_micros` hold and add the usage its answer reported. A failed
    /// call settles zero usage, so its hold is only released; a reported
    /// usage settles even past the budget, because the gateway already spent
    /// it. A key the book never admitted is a new key, so past the bound it is
    /// refused rather than grown.
    pub(crate) fn record(
        &self,
        tenant: &str,
        route: &str,
        reserve_tokens: u64,
        reserve_micros: u64,
        tokens: u64,
        micros: u64,
    ) -> Result<(), ModelError> {
        self.book.update(tenant, route, &|mut usage| {
            usage.pending_tokens = usage.pending_tokens.saturating_sub(reserve_tokens);
            usage.pending_micros = usage.pending_micros.saturating_sub(reserve_micros);
            usage.spent_tokens = usage.spent_tokens.saturating_add(tokens);
            usage.spent_micros = usage.spent_micros.saturating_add(micros);
            Ok(usage)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::{Limiter, ModelError};

    /// Two tenants sharing one limiter keep their own budgets: one tenant's
    /// burst to its token budget refuses only its own next call, and the other
    /// tenant still admits and records under the same route.
    #[test]
    fn sim_two_tenants_sharing_one_limiter_keep_their_own_budgets() -> Result<(), ModelError> {
        for seed in 0..16_u64 {
            let limiter = Limiter::new();
            let spent = format!("tenant-{seed}-spent");
            let fresh = format!("tenant-{seed}-fresh");
            limiter.record(&spent, "route", 0, 0, 1_000, 50)?;
            assert!(
                matches!(
                    limiter.before(&spent, "route", 1_000, u64::MAX, 0, 0),
                    Err(ModelError::BudgetExceeded {
                        tokens: 1_000,
                        limit: 1_000
                    })
                ),
                "seed {seed}: the spent tenant is refused at its budget"
            );
            limiter.before(&fresh, "route", 1_000, u64::MAX, 0, 0)?;
            limiter.record(&fresh, "route", 0, 0, 1, 0)?;
            limiter.before(&fresh, "route", 1_000, u64::MAX, 0, 0)?;
        }
        Ok(())
    }

    /// A full limiter refuses a new tenant-route key on both paths: `before`
    /// admits nothing past 256 keys, and `record` refuses rather than growing
    /// past the bound, while a key already held still admits.
    #[test]
    fn sim_a_full_limiter_refuses_a_new_key_on_record() -> Result<(), ModelError> {
        let limiter = Limiter::new();
        for index in 0..256_u32 {
            limiter.record(&format!("tenant-{index}"), "route", 0, 0, 0, 0)?;
        }
        assert!(
            matches!(
                limiter.record("tenant-new", "route", 0, 0, 0, 0),
                Err(ModelError::LimiterFull { limit: 256 })
            ),
            "a record past 256 keys is refused, never grown"
        );
        assert!(
            matches!(
                limiter.before("tenant-new", "route", u64::MAX, u64::MAX, 0, 0),
                Err(ModelError::LimiterFull { limit: 256 })
            ),
            "a call past 256 keys is refused before any gateway byte"
        );
        limiter.before("tenant-0", "route", u64::MAX, u64::MAX, 0, 0)?;
        Ok(())
    }

    /// Calls in flight share one budget: `before` holds each call's reserve
    /// as pending tokens under the same lock that checks the budgets, and
    /// `record` settles it to the reported usage. 100 and 1,000 threads on
    /// one tenant-route with a 900-token budget, each reserving and settling
    /// 10 tokens, admit exactly 90 calls each: no schedule spends past the
    /// budget, and the other tenant is untouched.
    #[test]
    fn sim_concurrent_reservations_hold_one_budget() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const BUDGET: u64 = 900;
        const RESERVE: u64 = 10;
        // BUDGET / RESERVE: the budget admits exactly this many calls.
        const ADMITTED: usize = 90;
        for seed in 0..4_u64 {
            for threads in [100_usize, 1000] {
                let limiter = Limiter::new();
                let tenant = format!("tenant-{seed}");
                let entered = Arc::new(Barrier::new(threads));
                let settled = Arc::new(Barrier::new(threads));
                let admitted = Arc::new(AtomicUsize::new(0));
                let refused = Arc::new(AtomicUsize::new(0));
                std::thread::scope(|scope| {
                    for _ in 0..threads {
                        scope.spawn(|| {
                            entered.wait();
                            let held = limiter
                                .before(&tenant, "route", BUDGET, u64::MAX, RESERVE, 0)
                                .is_ok();
                            settled.wait();
                            if held {
                                admitted.fetch_add(1, Ordering::Relaxed);
                            } else {
                                refused.fetch_add(1, Ordering::Relaxed);
                            }
                            if held {
                                assert!(
                                    limiter
                                        .record(&tenant, "route", RESERVE, 0, RESERVE, 0)
                                        .is_ok(),
                                    "seed {seed}: a settle after its admit never refuses"
                                );
                            }
                        });
                    }
                });
                let admitted = admitted.load(Ordering::Relaxed);
                let refused = refused.load(Ordering::Relaxed);
                assert_eq!(
                    admitted, ADMITTED,
                    "seed {seed} with {threads} threads: the budget admits exactly its share"
                );
                assert_eq!(
                    refused,
                    threads.saturating_sub(ADMITTED),
                    "seed {seed} with {threads} threads: the rest are refused, never spent"
                );
                assert!(
                    matches!(
                        limiter.before(&tenant, "route", BUDGET, u64::MAX, RESERVE, 0),
                        Err(ModelError::BudgetExceeded {
                            tokens: BUDGET,
                            limit: BUDGET
                        })
                    ),
                    "seed {seed}: the settled budget refuses the next call"
                );
                assert!(
                    limiter
                        .before(
                            &format!("tenant-{seed}-other"),
                            "route",
                            BUDGET,
                            u64::MAX,
                            RESERVE,
                            0
                        )
                        .is_ok(),
                    "seed {seed}: the burst never touches the other tenant"
                );
            }
        }
    }
}
