//! The one integration binary of the package (larry#945): every `tests/<name>.rs` is
//! a module of it, so the package links one test binary where it linked one for each file.
//! A new top-level `tests/*.rs` is declared here; `tests/it_root.rs` refuses an orphan.

#[path = "support/admitted.rs"]
mod admitted;
#[path = "support/atomic.rs"]
mod atomic;
#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/deadline.rs"]
mod deadline;
#[path = "mcp_support/eras.rs"]
mod eras;
#[path = "support/exec_cli.rs"]
#[cfg(unix)]
mod exec_cli;
mod fence_kit;
#[path = "support/gate_reader.rs"]
mod gate_reader;
#[path = "support/governed_whole.rs"]
mod governed_whole;
#[path = "support/http_wire.rs"]
mod http_wire;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/json_at.rs"]
mod json_at;
#[path = "support/larry_child.rs"]
mod larry_child;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
mod mcp_support;
#[path = "support/mock_model.rs"]
mod mock_model;
#[path = "support/mutants_case.rs"]
#[cfg(unix)]
mod mutants_case;
#[cfg(unix)]
mod older_record;
#[path = "support/origin.rs"]
mod origin;
#[path = "support/os_names.rs"]
mod os_names;
#[path = "support/ps.rs"]
mod ps;
#[path = "support/read_grant.rs"]
#[cfg(unix)]
mod read_grant;
#[path = "support/rng.rs"]
mod rng;
#[path = "support/route_cli.rs"]
#[cfg(unix)]
mod route_cli;
#[path = "support/route_journey.rs"]
#[cfg(unix)]
mod route_journey;
#[path = "support/route_key.rs"]
#[cfg(unix)]
mod route_key;
#[path = "support/route_spawn.rs"]
#[cfg(unix)]
mod route_spawn;
#[path = "support/route_tenant.rs"]
#[cfg(unix)]
mod route_tenant;
#[path = "support/rss.rs"]
mod rss;
#[path = "support/rust_files.rs"]
mod rust_files;
#[path = "mcp_support/schema.rs"]
mod schema;
#[path = "support/sealed_report.rs"]
#[cfg(unix)]
mod sealed_report;
#[path = "sim_kit/seed.rs"]
mod seed;
#[path = "support/serve_cli.rs"]
#[cfg(unix)]
mod serve_cli;
mod sim_kit;
#[path = "../src/sim_lanes.rs"]
mod sim_lanes;
mod support;
#[path = "support/temp_dir.rs"]
mod temp_dir;
#[path = "support/tree_digest.rs"]
#[cfg(unix)]
mod tree_digest;

#[cfg(unix)]
mod acp_harbor_journey;
mod adr_citation_journey;
mod adr_numbers;
mod adversarial_coverage;
mod borrowed_decode;
mod ci_fallback_job;
mod cli_help_journey;
mod code_journey;
mod cold_build_profile;
mod comment_voice;
#[cfg(unix)]
mod confine_path_journey;
mod construction;
mod consumer_surface_journey;
mod coverage_forward;
mod decode_constructors;
mod demo;
mod deps_register;
mod determinism;
#[cfg(unix)]
mod e2e_journey;
mod e30_questions;
mod e35_consumer;
mod e47_protocol;
mod e63_forged_claims;
mod e65_display_binding;
mod embed_docs;
mod errors;
mod estate_surface;
#[cfg(unix)]
mod executor_fence_journey;
#[cfg(unix)]
mod executor_idempotency_journey;
#[cfg(unix)]
mod executor_journey;
#[cfg(unix)]
mod executor_leftovers_journey;
#[cfg(unix)]
mod executor_policy_journey;
#[cfg(unix)]
mod executor_withdraw_journey;
mod fence;
mod fence_recovery;
mod hostile_input;
mod invariant_cites;
mod issue_link_job;
mod it_root;
mod journal_key_hygiene;
#[cfg(unix)]
mod legacy_route_journey;
mod lifecycle;
mod mcp_stdio_journey;
#[cfg(unix)]
mod model_cli_journey;
#[cfg(unix)]
mod mutants_hostile_journey;
#[cfg(unix)]
mod mutants_paged_journey;
#[cfg(unix)]
mod mutants_plan_adversary_journey;
mod mutants_source_journey;
#[cfg(unix)]
mod mutants_verdict_journey;
mod nextest_priority;
mod open_work_cost;
#[path = "support/plan_lane.rs"]
#[cfg(unix)]
mod plan_lane;
#[cfg(unix)]
mod proof_floor_journey;
#[cfg(unix)]
mod provider_kinds_journey;
#[cfg(unix)]
mod receipt_journey;
#[cfg(unix)]
mod receipt_seed_journey;
mod release_manifest;
mod replay_expiry;
mod replay_pinned;
mod retired_advice_journey;
#[cfg(unix)]
mod route_cli_journey;
#[cfg(unix)]
mod route_kind_journey;
#[cfg(unix)]
mod route_price_journey;
#[cfg(unix)]
mod route_price_rates_journey;
#[cfg(unix)]
mod route_select_journey;
#[cfg(unix)]
mod secondary_fault_journey;
#[cfg(unix)]
mod serve_journey;
mod ship_checklist;
mod sim_answered_restore;
mod sim_auth_owner;
mod sim_authority_equation;
mod sim_boundary_authority;
mod sim_bounds;
mod sim_budget;
mod sim_budget_restore;
mod sim_cancel;
#[cfg(unix)]
mod sim_chaos_restart;
mod sim_code_sandbox;
mod sim_code_sandbox_late;
mod sim_consumer;
mod sim_contract_identity;
mod sim_coverage_admission;
mod sim_coverage_approval;
mod sim_coverage_boundary;
mod sim_coverage_projection;
mod sim_crash_restore;
mod sim_denials;
mod sim_digests;
mod sim_duplicate_operation;
mod sim_duplicates;
mod sim_epoch_story;
mod sim_epochs;
mod sim_error_derive;
#[cfg(unix)]
mod sim_exec_gate;
mod sim_fence;
mod sim_fence_model;
mod sim_fixture;
#[cfg(unix)]
mod sim_forged_restore;
mod sim_ids;
#[cfg(unix)]
mod sim_journal_bytes;
#[cfg(unix)]
mod sim_journal_fork;
mod sim_journal_quota;
mod sim_keyed_journal;
mod sim_large_payload;
mod sim_legacy_digests;
mod sim_lifecycle;
mod sim_mcp_compat;
mod sim_mcp_protocol;
mod sim_mcp_stateless;
mod sim_mcp_stdio;
mod sim_mock_model;
mod sim_model_budget;
mod sim_model_client;
mod sim_multitenant;
mod sim_no_scope;
mod sim_one_door;
mod sim_payload_digest;
mod sim_principal_proof;
mod sim_rebuild_clean;
mod sim_reconcile;
mod sim_renewed_lease;
mod sim_replay;
mod sim_rerank_faults;
mod sim_retry_window;
#[cfg(unix)]
mod sim_route_price;
#[cfg(unix)]
mod sim_route_resolve;
#[cfg(unix)]
mod sim_route_table;
mod sim_runtime_lifetime;
mod sim_runtime_settings;
mod sim_sealed_intent;
#[cfg(unix)]
mod sim_serve;
#[cfg(unix)]
mod sim_serve_hostile;
mod sim_tenant_caps;
mod sim_tick_work;
#[cfg(unix)]
mod tenant_keys_journey;
mod tick_refusals;
#[path = "support/wide_lane.rs"]
#[cfg(unix)]
mod wide_lane;
mod windows_gates;
mod workflow_promises;
mod workspace;
