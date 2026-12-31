---
type: Invariants
title: Larry invariants, Runtime effects and authority
description: The runtime rules on an effect: its retry, its reconciliation, the grant it needs, its ceiling and its budget, one rule per line.
resource: /docs/invariants/14-runtime-effects.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-30}
verified: none
reviewed: {by: claude-code, method: rules moved from 03-runtime-2.md word for word, larry#1097}
status: public-alpha
stale_after: 2027-01-13
sources: [/INVARIANTS.md, larry#1097]
---

# Larry invariants: Runtime effects and authority

- An open retry-safe effect is re-dispatched only when `lgwks_runtime::kernel::retry::retry_admissible` admits it: `dispatched` is the `EffectKey` the last mutating reach warranted (after a restore, the key its intent names at its recorded attempt), `proposed` the digest of the intent a resend carries,
  - the deduplication contract only the owner's `EffectOwner::deduplication_window` (default `None`), and an effect no reach sent carries `EffectEvidence::NotApplied`; the effect's authority lease (pinned `observed_at` to `valid_until`) is the deadline, a refusal other than authority records one `Unknown` and spends the dispatch budget,
  - and a refusal for authority alone is the fence's; a mutating reach with no live entry is denied `AuthorityExpired`, and a `spend` refusal after the owner ran is the tick refusal `RuntimeError::Unspent`, never `fenced`.
  - Why: a resend past the approval behind it is consent by timeout (E30), a second retry rule beside the estate owner drifts (larry#78, ADR 0017), and one key passed as both inputs and a contract minted from the submitter's own strategy let an endpoint that never deduplicated get three sends (larry#197, ADR 0112). Test:
  - `tests/sim_retry_window.rs` (`sim_a_retry_needs_the_owners_window_or_proof_it_never_left`), `runtime::retry::sim::sim_retry_decision_matches_the_attempt_budget_for_every_seed`, `tests/sim_reconcile.rs` (`sim_reconcile_retry_past_authority_expiry_dispatches_once_and_stays_open`,
  - `sim_reconcile_a_refused_retry_leaves_reconciliation_and_the_journal_stops_growing`, `sim_reconcile_a_restored_retry_past_expiry_never_redispatches`), `tests/sim_auth_owner.rs` (`sim_a_lease_that_ends_after_the_retry_decision_is_denied_at_the_reach`), `runtime::admission::tests::sim_bounds::sim_a_count_refused_after_the_reach_is_unspent_and_never_fenced`.
- A strategy that leaves an unknown permanent (`RequiresHuman`, `AlwaysCompensate`) reaches no owner, and every reconciliation pass it takes spends one unit of the reconciliation budget,
  - so an effect left open that was never sent appends at most `max_effect_attempts` `Unknown` records and is then left visibly unresolved rather than growing the journal every tick; `restore` reads that budget from the journal's recorded `Unknown` outcomes, so a restart appends no more.
  - Why: the reconciliation budget is the one bound on an effect kept open and it bound nothing on this branch, so a fenced effect recorded one outcome per tick until `JournalFull`, and each restart bought another whole budget of them (larry#330, larry#332).
  - Test: `tests/sim_reconcile.rs` (`sim_reconcile_a_fenced_unknown_records_at_most_the_attempt_budget`), `tests/sim_budget_restore.rs` (`sim_a_crash_at_every_point_never_spends_past_the_budget`).
- Policy and capability coverage is `lgwks_runtime::gate::GrantSet::admit` over each `Scope`'s dotted capability, and the recorded denial names the first uncovered scope in sorted order; admission mints a `cap::Auth` proof leased for the pinned validity on the runtime clock, every mutating reach presents it after the fence,
  - and restore re-issues only the lease left.
  - An effect names at least one scope: `EffectRequest::new` and its decode refuse an empty set as `AuthorityError::NoScope`, `submit_protocol` refuses a scope-less `Submit` before any write, one held pending is refused before its run is tracked and recorded as `CommandRefusal::NoScope`, and a deficit that names no required scope denies the first one.
  - Why: a grant must hold at the call, not only at admission, a second coverage rule beside the estate owner drifts (larry#77, ADR 0018), and coverage judged scope by scope let an empty set pass every check while an unmapped deficit read as covered (CWE-862, CWE-636, larry#476, ADR 0175). Test:
  - `tests/sim_no_scope.rs` (`sim_a_scope_less_effect_is_refused_for_two_tenants`), `replay::tests` (`sim_unmapped_deficit_denies`, `an_effect_with_no_scope_is_refused`), `tests/sim_denials.rs` (`sim_denials_coverage_matches_the_reference_rule_for_every_seed`), `tests/e63_forged_claims.rs` (`e63_a_proof_past_its_lease_is_refused_before_the_owner_is_reached`,
  - `e63_two_tenants_never_share_a_proof`), `gate::tests::a_reissued_proof_carries_only_the_remaining_lease`.
- An effect past a run's per-run ceiling (`MAX_EFFECTS_PER_RUN`) is refused `EffectLimitReached` before the run advances or any transition is journalled, so effect N+1 writes nothing and the journal does not grow;
  - checked after the advances, the refusal left the run in `Reconciling` with two transitions journalled for an effect that never existed (larry#863). Test: `runtime::admission::tests::sim_bounds::sim_the_effect_ceiling_refuses_before_the_run_advances`.
- The runtime's budget map is bounded by the run table: a counter enters when a tenant's effect reserves and leaves with the tenant's last tracked run, and an absent counter reads the initial budget less the retired store's spend, so a returning tenant pays for what it spent before and no budget returns (larry#864, larry#489).
  - `restore` seeds counters only for tenants the run table still holds; test `runtime::retire::sim_budget` `sim_a_retired_tenants_counter_leaves_the_budget_map`, `a_returning_tenant_reads_the_remainder_its_retired_runs_left`.
