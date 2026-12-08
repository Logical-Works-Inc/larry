//! `contract/APPROVED.toml` is audited in the suite by the checker that owns its rules
//! (`lgwks_deps`, the library behind `lgwks-deps check .`), so a manifest edge and its approval
//! cannot drift apart unseen (larry#766, ADR 0197).

use std::error::Error;
use std::path::Path;

use lgwks_deps::Refusal;

/// The licence findings the checker raises on its own: it refuses an identifier that is only one
/// choice of an `OR` beside an accepted one (SPDX 2.3.1 Annex D.4.2), logicalworks-crates#1181.
/// Each pair is a crate and the identifiers named; it goes when the checker reads `OR`. Rustls
/// left its direct row with larry#930 (ADR 0259), so only the rustix pair is left.
const CHECKER_DEFECT: [(&str, &str); 1] = [("rustix", "LLVM-exception")];

/// Every refusal of the audit but two kinds: the checker's own `OR` findings, and an expired
/// review, which is judged against the day it runs and so belongs to the command, not the suite.
#[test]
fn the_dependency_register_admits_every_edge() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ((_, refusals), cleanup) = lgwks_deps::check_dependencies(root)?.into_parts();
    assert!(
        cleanup.is_none(),
        "the checker left a Cargo capture file behind: {cleanup:?}"
    );

    let mut defect = Vec::new();
    let mut others = Vec::new();
    for refusal in refusals {
        match refusal {
            Refusal::RetireExpired { .. } => {}
            // A register that records another expression than the package declares is this
            // repository's drift, never the checker's finding.
            Refusal::LicenseNotAccepted {
                krate,
                approved,
                declared,
                rejected,
                ..
            } if approved == declared => defect.push((krate, rejected.join(" "))),
            other => others.push(other.to_string()),
        }
    }

    assert_eq!(
        others,
        Vec::<String>::new(),
        "contract/APPROVED.toml and the manifests disagree"
    );
    let expected: Vec<(String, String)> = CHECKER_DEFECT
        .iter()
        .map(|&(krate, rejected)| (krate.to_owned(), rejected.to_owned()))
        .collect();
    assert_eq!(
        defect, expected,
        "a licence finding outside logicalworks-crates#1181"
    );
    Ok(())
}
