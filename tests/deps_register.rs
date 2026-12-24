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

    let pending = refusals
        .iter()
        .filter(|refusal| runtime_rename_pending(refusal))
        .count();
    assert_eq!(
        pending, 1,
        "the rename exception matches the one edge it names; a release that knows lgwks_runtime retires it"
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
/// Drop this exception when the release lands. Only the normal crates.io edge is excepted, whole:
/// a git or other registry source that merely contains the index URL is refused.
fn runtime_rename_pending(refusal: &Refusal) -> bool {
    matches!(
        refusal,
        Refusal::UnregisteredEdge { krate, requirement, source, kind, .. }
            if krate == "lgwks_runtime"
                && requirement == "=0.2.0"
                && source == CRATES_IO
                && kind == "normal"
    )
}

/// The crates.io index as Cargo reports a source from it.
const INDEX: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// How lgwks_deps names a crates.io source: the class, then the source as Cargo reports it.
const CRATES_IO: &str = concat!(
    "registry:",
    "registry+https://github.com/rust-lang/crates.io-index"
);

/// The rename exception covers one edge exactly. Story: a manifest points `lgwks_runtime` at a git
/// URL or another registry whose address contains the crates.io index URL, at another version, as
/// a build or dev edge, or names another crate; each is still a refusal the suite reports.
#[test]
fn the_rename_exception_admits_only_the_crates_io_edge() {
    let edge =
        |krate: &str, requirement: &str, source: &str, kind: &str| Refusal::UnregisteredEdge {
            consumer: "lgwks_larry".to_owned(),
            krate: krate.to_owned(),
            requirement: requirement.to_owned(),
            source: source.to_owned(),
            kind: kind.to_owned(),
        };
    assert!(runtime_rename_pending(&edge(
        "lgwks_runtime",
        "=0.2.0",
        CRATES_IO,
        "normal"
    )));
    let lookalike = format!("git:git+{INDEX}");
    let mirror = format!("registry:sparse+{INDEX}");
    for refused in [
        edge("lgwks_runtime", "=0.2.0", &lookalike, "normal"),
        edge("lgwks_runtime", "=0.2.0", &mirror, "normal"),
        edge(
            "lgwks_runtime",
            "=0.2.0",
            &format!("{CRATES_IO}#evil"),
            "normal",
        ),
        edge("lgwks_runtime", "=0.2.1", CRATES_IO, "normal"),
        edge("lgwks_runtime", "=0.2.0", CRATES_IO, "dev"),
        edge("lgwks_runtime", "=0.2.0", CRATES_IO, "build"),
        edge("lgwks_runtimes", "=0.2.0", CRATES_IO, "normal"),
        edge("lgwks_bot", "=0.2.0", CRATES_IO, "normal"),
    ] {
        assert!(!runtime_rename_pending(&refused), "excepted: {refused}");
    }
    assert!(!runtime_rename_pending(&Refusal::RetireExpired {
        krate: "lgwks_runtime".to_owned(),
        field: "retire.review".to_owned(),
        review: "2026-01-01".to_owned(),
        today: "2026-12-21".to_owned(),
    }));
}
