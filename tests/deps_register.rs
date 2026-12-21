//! `contract/APPROVED.toml` is audited in the suite by the checker that owns its rules
//! (`lgwks_deps`, the library behind `lgwks-deps check .`), so a manifest edge and its approval
//! cannot drift apart unseen (larry#766, ADR 0197).

use std::error::Error;
use std::path::Path;

use lgwks_deps::Refusal;

/// Every refusal of the audit but an expired review, which is judged against the day it runs and so
/// belongs to the command, not the suite. Since lgwks_deps 9.3.0 the checker reads an SPDX `OR`
/// (SPDX 2.3.1 Annex D.4.2, logicalworks-crates#1181, closed), so rustix's
/// `Apache-2.0 WITH LLVM-exception OR ...` is admitted and no licence finding is exempt (larry#942).
#[test]
fn the_dependency_register_admits_every_edge() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ((_, refusals), cleanup) = lgwks_deps::check_dependencies(root)?.into_parts();
    assert!(
        cleanup.is_none(),
        "the checker left a Cargo capture file behind: {cleanup:?}"
    );

    let others: Vec<String> = refusals
        .into_iter()
        .filter(|refusal| {
            !matches!(refusal, Refusal::RetireExpired { .. }) && !runtime_rename_pending(refusal)
        })
        .map(|refusal| refusal.to_string())
        .collect();

    assert_eq!(
        others,
        Vec::<String>::new(),
        "contract/APPROVED.toml and the manifests disagree"
    );
    Ok(())
}

/// Upstream logicalworks-crates#1351 put `lgwks_runtime` in the estate list on main, but the
/// newest published `lgwks_deps` (9.4.0) still knows only the old name. Until logicalworks-crates#1390
/// ships that release, the one registry edge to `lgwks_runtime` is the known rename gap; no
/// approval row can admit an estate crate, and a boundary row would widen the licence policy.
/// Drop this exception when the release lands.
fn runtime_rename_pending(refusal: &Refusal) -> bool {
    matches!(
        refusal,
        Refusal::UnregisteredEdge { krate, requirement, source, .. }
            if krate == "lgwks_runtime"
                && requirement == "=0.1.0"
                && source.contains("registry+https://github.com/rust-lang/crates.io-index")
    )
}
