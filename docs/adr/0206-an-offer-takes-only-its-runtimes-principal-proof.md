---
type: ADR
title: An offer takes only its runtime's principal proof
description: A runtime hands out one principal issuer, and an offer names a worker only through a proof that issuer made.
resource: /docs/adr/0206-an-offer-takes-only-its-runtimes-principal-proof.md
tags: [larry, adr, runtime, authority, identity]
generated: {by: claude-code, at: 2026-11-29}
verified: {by: claude-code, method: the runtime sims and the executor journeys on a build box, 2026-11-29}
status: stable
stale_after: 2027-02-01
sources: [crates/larry-runtime/src/protocol.rs, crates/larry-runtime/src/runtime/ingress.rs, src/executor/gate.rs, crates/larry-runtime/tests/sim_principal_proof.rs]
---

# ADR 0206: an offer names a worker only through a proof

## Status

Accepted, 2026-11-29 (larry#488, part of the review under larry#475). Moving this onto
Secure-Authority is open (larry#418).

## Context

`ProtocolOffer::authenticated` was public and took a bare `WorkerId`. "Host-authenticated" was a
name, not a type. Code that built an offer could name any worker, then answer that worker's question
as if it were the person asked (CWE-290).

## Decision

- `Runtime::principal_issuer` hands out one `PrincipalIssuer`. A second call is
  `ProtocolError::IssuerTaken`.
- Only the issuer makes a `PrincipalProof`. A proof holds the issuing runtime's mark, one tenant and
  one worker. It has no public constructor and no decoding.
- `ProtocolOffer::authenticated` takes a proof.
- The one door refuses a proof of another runtime, or of another tenant, as
  `ProtocolError::ForeignPrincipal`, for every command kind, before anything is held.
- A restored runtime makes its own mark, so a proof does not outlive its process.
- The executor takes the issuer as soon as it restores the runtime and proves the worker it holds.

## Rejected

- `lgwks_bot` `cap::Auth` as the proof: its `GrantSet` is public, so any caller makes one for any
  name, and it proves that scopes are covered, not who is speaking.
- A public constructor for tests: it is the bare id again, one call later.
- Drop a foreign proof and treat the offer as unnamed: a `Submit` would then run with no principal,
  which fails open.
- Pass the issuer out of `Runtime::new` and `restore`: every caller changes, and a caller that asks
  for no person still has to drop it.

## Consequences

- The guarantee is a type and a hand-over inside one process. Whoever holds `&mut Runtime` before the
  host takes the issuer can take it, so a host takes it first.
- The issuer does not authenticate anyone itself. The host's authentication layer holds it.
- The `compile_fail` example on `authenticated` runs under `cargo test --doc`, which no CI lane runs.
  CI holds the signature through `tests/sim_principal_proof.rs`, which does not compile against a
  method that takes an id.
- Reverse this when Secure-Authority issues principal proofs (larry#418): its proof replaces this one.
