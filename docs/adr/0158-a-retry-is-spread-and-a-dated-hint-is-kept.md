---
type: ADR
title: "ADR 0158: a retry is spread per run, and a dated Retry-After is kept"
description: Why Larry draws full jitter from a stream each run names, and reads Retry-After as delta-seconds or an HTTP-date, at most one day.
resource: /docs/adr/0158-a-retry-is-spread-and-a-dated-hint-is-kept.md
tags: [larry, adr, model, retry]
generated: {by: claude-code, at: 2026-11-28}
verified: {by: claude-code, method: a_date_form_retry_after_is_honoured red then green; model::pacing::sim on the build box, 2026-11-28}
status: accepted
stale_after: 2027-05-28
sources: [larry#509, larry#475, RFC 9110 5.6.7 and 10.2.3, lgwks_std::retry, lgwks_std::seeded]
---

# 0158: a retry is spread per run, and a dated Retry-After is kept

Status: accepted, 2026-11-28 (larry#509). Extends ADR 0003 and ADR 0118.

## Context

The jitter draw was under 1,000 entropy words. `RetryPolicy::delay` takes the word modulo
the backoff in nanoseconds, so it moved a wait by less than 1 us. The seed was the tenant
and route, so every run of a tenant drew the same words. A terminal session drew none. A
`Retry-After` written as an HTTP-date was dropped, and the call was sent again at once.

## Decision

- `model::pacing` owns the wait. `client::is_retryable` stays the one retry owner.
- Full jitter: the wait is `RetryPolicy::delay` at the next word of an
  `lgwks_std::seeded::Seeded` stream, uniform from zero to the capped backoff (30 s).
- The stream is named by tenant, route and run id. The executor's brief step and the
  terminal session name their run. A client no run named waits the plain backoff.
- A `Retry-After` is a floor. A seeded client adds its jittered backoff on top of it.
- `Retry-After` is delta-seconds or an HTTP-date in the three RFC 9110 forms. The calendar
  is `lgwks_std::time`. The date is read on the client's injected clock.
- The value is whole seconds, rounded up, at most 86,400. A past date is zero. A header
  that is neither form is ignored and the backoff decides.

Rejected: decorrelated jitter. It needs the last wait as state and a second backoff rule
beside `RetryPolicy`. Rejected: `rand` or the wall clock as entropy. One run must replay
its waits. Rejected: `jiff` through `lgwks_deps` for three fixed date forms.

## Consequences

- The executor, the session and `larry model` still refuse every wait that is not zero
  (ADR 0008). With them, a dated hint still ahead now ends the call with the 429 and its
  wait. A spread backoff is seen only by a caller that waits.
- A leap second (`:60`) is not read, because the estate calendar refuses it.
- A 503 carries no `Retry-After` into `ModelError::Server`. That is unchanged.
- Reverse the one-day bound if a gateway's sealed refusals show a longer real wait.
- Falsifiers: `model::pacing::sim`
  (`sim_one_thousand_clients_after_one_rate_limit_spread_their_retries`,
  `sim_one_run_replays_one_wait_sequence_and_another_run_differs`,
  `sim_a_seeded_wait_stays_between_the_hint_and_the_cap`,
  `sim_a_date_is_read_on_the_injected_clock`, `every_retry_after_form_is_read_or_refused`,
  `sim_the_client_waits_a_hint_that_just_fits_the_deadline`,
  `the_module_header_cites_the_decision_that_owns_it`,
  `a_two_digit_year_is_placed_within_fifty_years`) and `tests/model_cli_journey.rs`
  (`a_date_form_retry_after_is_honoured`).
