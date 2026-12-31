---
type: Invariants
title: Larry invariants, Runtime admission and questions
description: The runtime rules on what enters a run: commands, their acknowledgement, questions and answers, one rule per line.
resource: /docs/invariants/15-runtime-admission.md
tags: [larry, invariants]
generated: {by: claude-code, at: 2026-12-30}
verified: none
reviewed: {by: claude-code, method: rules moved from 03-runtime-2.md word for word, larry#1097}
status: public-alpha
stale_after: 2027-01-13
sources: [/INVARIANTS.md, larry#1097, larry#79]
---

# Larry invariants: Runtime admission and questions

- A command enters the runtime only through `Runtime::submit_protocol` or its batch form `submit_protocol_all`, which journal it before answering; a batch of up to `MAX_READY_WORK` commands, each under its own offer, is made durable by one sync, a refused sync takes every one back out of memory, and a question or an answer takes a sync of its own (larry#817,
  - ADR 0246; `runtime::admission::tests::sim_batch` `sim_a_batch_is_admitted_with_one_sync_and_a_refused_sync_admits_none` and `sim_a_batch_whose_sync_is_refused_leaves_nothing_pending`, `tests/sim_one_door.rs` `sim_a_batch_through_the_door_is_answered_in_order_and_durable_on_return`); so the payload ceiling,
  - negotiation and the tenant's share of the pending set bind every caller and no unjournaled queue sits beside it (larry#485, ADR 0184; `tests/sim_one_door.rs` (`an_oversized_payload_through_submit_is_refused`, `sim_tenant_a_fills_ready_and_tenant_b_still_admits`)).
  - It agrees the highest version both ranges hold (the range `RuntimeSettings` names, 1..=1 by default) and the capabilities the command needs (`SubmitCommand`;
  - `HumanQuestion`, never when headless), requires the offer's tenant to be the command's, and refuses a new command at a full pending set with `Overloaded` and a fixed 4-tick retry; each refusal is a typed `ProtocolError` that admits and appends nothing.
  - A retry or reuse of an identity the journal or a retired run's rows hold takes no place, so a full set answers it as at any other time (larry#491, ADR 0226; test `tests/sim_one_door.rs` `sim_a_duplicate_behind_a_full_pending_set_is_answered_this_tick`).
  - Why: a second door skipped the ceiling and the share, so an oversized command was authorized and one tenant filled every slot, a client refused after queueing spends capacity and journal entries, and a wall-clock backoff breaks replay (larry#101, larry#485, E47, ADR 0020).
  - Test: `tests/e47_protocol.rs` (`e47_refusals_are_actionable_scoped_and_non_mutating`, `e47_overload_backoff_is_bounded_deterministic_and_does_not_append`, `e47_seeded_negotiation_replays_the_same_trace_for_one_thousand_seeds`, `e47_a_displayed_command_through_protocol_ingress_dispatches_its_bound_effect`).
- A protocol command, displayed or not, is acknowledged only after `Runtime::admit` has journaled and synced it (its display held in memory); the pending set is the journal's commands without `CommandAccepted` and the cut submissions below, in journal order, bounded by `MAX_READY_WORK` and rebuilt by `restore` from the journal alone;
  - `restore` also holds pending a run's first accepted, unrefused submission whose run reached no intent, and reduces it from the step it was cut at; on a restored fence every submission waits unreserved, reported `fenced`, until the first contact with the authority source (larry#1050; `tests/sim_journal_bytes.rs`, `runtime::admission::tests::sim_contact`);
  - until that contact a `Cancel` or an `Answer` is bounded beside the waiting submissions, not behind them, so the stop control stays real;
  - a conflicting retry or another tenant's run writes nothing; a `Steer` is promoted only once every effect of its run is reconciled as succeeded, failed or compensated, and that run's later commands wait behind it.
  - Why: an acknowledged input lost to a kill -9 is a lie to the caller, and a correction must not contradict an effect whose outcome is open (larry#100, E28, ADR 0025).
  - Test: `runtime::admission::tests` (`sim_an_acknowledged_admission_survives_a_crash_and_is_reduced_once`, `a_correction_waits_for_its_runs_effect_to_settle`, `a_permanent_unknown_keeps_a_correction_pending`, `a_foreign_tenant_cannot_admit_onto_a_pending_run`, `the_pending_set_refuses_past_its_bound_and_recovers`).
- A question (`Ask`) and its answer (`Answer`) enter only through `submit_protocol` from a non-headless client offering `HumanQuestion` and authenticated by the offer's principal proof, are checked at their durable admission (only the runtime's one `PrincipalIssuer`, handed out once, makes a proof, and the door refuses one another runtime made,
  - or one for another tenant, as `ForeignPrincipal` for every kind before anything is held: a bare worker id let any caller answer as someone else, larry#488, ADR 0206, CWE-290; `tests/sim_principal_proof.rs` (`sim_an_offer_takes_only_the_proof_its_runtime_issued`, `sim_a_restored_runtime_refuses_the_proofs_of_the_one_before_it`)) and journaled,
  - and the question book is a fold over the journal that applies the same principal binding, so a restore re-derives the verdict; a pending question holds its `Submit` (only an `Ask`, `Answer` or `Cancel` of that run passes), an answer counts only from that principal, which must be the question's respondent and never its requester, about its exact run,
  - operation, content digest and schema, once, before expiry, on an open run with no cancellation pending, within the offered scopes; a `Submit` with a question is admitted only when approved with its exact digest and scopes and only for a use before `expires_at`, otherwise denied `NotApproved` with nothing reserved;
  - an `Ask` that expires more than `question_horizon` (7 days unless set, at most 30) past its asking is refused `ExpiresPastHorizon` and writes nothing, so no question parks a tenant's share of the pending set (larry#867, ADR 0245;
  - `e30_a_question_past_the_horizon_is_refused_and_nothing_is_written`); at most `max_pending_questions` (256 by default and at most: `Runtime::new` and `restore` refuse more, larry#295) questions are pending for every tenant together, and one tenant holds at most its share of them beside that bound (larry#333).
  - Why: expiry, cancellation or a missing human is never consent, a client that declares its own respondent answers itself, an approval used past expiry is not consent either, and a question lost to a kill -9 is an approval forged or lost (larry#98, E30, D25, ADR 0027, larry#331, ADR 0080). Test:
  - `tests/e30_questions.rs` (`e30_concurrent_questions_keep_exact_bindings_and_unrelated_waits`, `e30_expiry_and_cancellation_never_become_consent`, `e30_a_headless_client_is_refused_and_nothing_is_written`, `e30_an_approval_covers_only_its_exact_content`, `e30_pending_questions_refuse_past_their_bound_and_recover`,
  - `e30_a_client_that_asks_and_answers_itself_is_refused_and_nothing_is_reserved`, `e30_an_approval_used_after_expiry_is_not_approved`, `sim_e30_a_question_and_its_answer_survive_a_crash`).
- The run view judges a fact before the journal takes it: every rule sits in `RecordFold::check`, which `ProjectionBackend::admit` runs before `Journal::record`, so a fact the view refuses is never written, and a refused one leaves the view as it was for every tenant.
  - Why: a refused fact that is already written is refused again by each restart, and one tenant's refusal must not stop the others (larry#79, larry#329, D04).
  - Test: `tests/view_refusals.rs` `a_fact_the_view_refuses_is_never_written`, `tests/sim_forged_restore.rs` `sim_each_forged_record_class_is_refused_at_restore`.
