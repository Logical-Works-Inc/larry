//! larry#496: a repository is authorized, stored and bound only by the identity the kernel
//! resolves it to. Every other spelling of it settles to that one identity or is refused typed,
//! and a path that no longer resolves to itself runs nothing.
//!
//! Source: CWE-59 (link following) and CWE-367 (time of check, time of use).

use std::error::Error;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use crate::contracts::binding::{BindingError, BindingField};
use crate::runtime::error::RuntimeError;
use lgwks_std::seeded::Seeded;

use super::ExecError;
use super::gate::{self, Subject, admit_and_run};
use super::prepared::prepare;
use super::receipt::Seal;
use super::repo_identity;
use super::sim_tree::{scratch, settings};
use crate::governance::sim_support::SimError;

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// A repository `Repo<n>/Inner` under `root` with every hostile name beside it, and the
/// spellings that name it or name nothing.
struct Spellings {
    /// The repository's one identity.
    identity: PathBuf,
    /// Names that resolve to it.
    same: Vec<PathBuf>,
    /// Names that resolve to nothing.
    nothing: Vec<PathBuf>,
}

/// The seeded tree and spellings under `root`, which is already resolved.
fn spellings(root: &Path, seed: u64) -> Result<Spellings, SimError> {
    let mut stream = Seeded::from_seed(seed);
    let name = format!("Repo{}", stream.below(1_000_000)?);
    let identity = root.join(&name).join("Inner");
    std::fs::create_dir_all(&identity)?;
    std::fs::create_dir(root.join(&name).join("side"))?;
    symlink(&identity, root.join("link"))?;
    symlink(root.join("link"), root.join("chain"))?;
    symlink(root.join("nowhere"), root.join("dangling"))?;
    symlink(root.join("loop"), root.join("loop"))?;
    let mut same = vec![
        identity.clone(),
        PathBuf::from(format!("{}/", identity.display())),
        identity.join("."),
        root.join(&name).join("side/../Inner"),
        root.join("link"),
        root.join("chain/"),
        root.join("link/../Inner"),
    ];
    let mut nothing = vec![
        root.join("dangling"),
        root.join("dangling/Inner"),
        root.join("loop"),
        root.join(format!("missing{}", stream.below(1_000_000)?)),
        // A missing parent: `..` is never folded away by name.
        root.join("nowhere/../link"),
        root.join(OsStr::from_bytes(b"bad\xff\xfename")),
    ];
    // A case-insensitive volume names the same directory in either case; a case-sensitive
    // one has no such directory.
    let folded = root.join(name.to_uppercase()).join("INNER");
    if folded.exists() {
        same.push(folded);
    } else {
        nothing.push(folded);
    }
    Ok(Spellings {
        identity,
        same,
        nothing,
    })
}

/// Every name of one repository is authorized as its one identity, only that identity binds,
/// and a name of nothing is refused typed by both the authorizer and the binder.
#[test]
fn sim_hostile_repo_spellings_bind_one_identity_or_are_refused() -> TestResult {
    let state = scratch("identity-spellings-state")?;
    let settings = settings(&state, None)?;
    let prepared = prepare(&settings)?;
    let tenant = prepared.tenant_text.as_str();
    for seed in 0..64 {
        let root = scratch("identity-spellings-root")?;
        let drawn = spellings(&root, seed)?;
        for name in &drawn.same {
            let got = prepared
                .ledger
                .authorized_repo(tenant, &state, name, true)?;
            assert_eq!(
                got.as_os_str(),
                drawn.identity.as_os_str(),
                "seed {seed}: {name:?} is another key"
            );
            let bound = repo_identity::bound(name);
            if name.as_os_str() == drawn.identity.as_os_str() {
                assert_eq!(bound.as_ref(), Ok(&drawn.identity), "seed {seed}");
            } else {
                assert_eq!(
                    bound,
                    Err(BindingError::Changed {
                        field: BindingField::Symlink
                    }),
                    "seed {seed}: {name:?} bound by its spelling"
                );
            }
        }
        for name in &drawn.nothing {
            let got = prepared.ledger.authorized_repo(tenant, &state, name, true);
            assert!(
                matches!(got, Err(ExecError::RepoPath { ref repo, .. }) if repo == name),
                "seed {seed}: {name:?}: {got:?}"
            );
            let bound = repo_identity::bound(name);
            assert!(
                matches!(
                    bound,
                    Err(BindingError::Unresolved {
                        field: BindingField::Resource,
                        ..
                    })
                ),
                "seed {seed}: {name:?}: {bound:?}"
            );
        }
    }
    Ok(())
}

/// An authorized repository removed, or swapped for a link, before the gate binds it is a
/// typed binding error and the body never runs.
#[test]
fn sim_a_repository_changed_between_check_and_bind_runs_nothing() -> TestResult {
    let state = scratch("identity-race-state")?;
    let settings = settings(&state, None)?;
    let prepared = prepare(&settings)?;
    for seed in 0_u64..16 {
        let root = scratch("identity-race-root")?;
        let drawn = spellings(&root, seed)?;
        let repository = prepared.ledger.authorized_repo(
            prepared.tenant_text.as_str(),
            &state,
            &drawn.identity,
            true,
        )?;
        let moved = root.join("moved");
        std::fs::rename(&repository, &moved)?;
        let want = if seed.is_multiple_of(2) {
            BindingError::Unresolved {
                field: BindingField::Resource,
                kind: std::io::ErrorKind::NotFound,
            }
        } else {
            symlink(&moved, &repository)?;
            BindingError::Changed {
                field: BindingField::Symlink,
            }
        };
        let mut ran = false;
        let outcome = admit_and_run(
            Subject {
                required: gate::isolated_scopes(),
                path: &repository,
                bytes: b"document",
            },
            &settings,
            &format!("race-{seed}"),
            "digest",
            prepared.tenant,
            Seal {
                id: prepared.seal_id,
                key: &prepared.seal_key,
            },
            || {
                ran = true;
                Err(ExecError::PathUnset)
            },
        );
        assert!(!ran, "seed {seed}: nothing runs over a changed repository");
        assert!(
            matches!(outcome, Err(ExecError::Gate(RuntimeError::Binding(got))) if got == want),
            "seed {seed}: {outcome:?}"
        );
    }
    Ok(())
}

/// A root whose resolved name is not UTF-8 is refused and not stored: a lossy copy would
/// admit the directory that is literally named by the replacement character.
#[test]
fn sim_a_root_that_is_not_utf_text_is_never_stored_by_another_name() -> TestResult {
    let state = scratch("identity-root-state")?;
    let settings = settings(&state, None)?;
    let prepared = prepare(&settings)?;
    let tenant = prepared.tenant_text.as_str();
    for seed in 0..16 {
        let root = scratch("identity-root-base")?;
        let mut stream = Seeded::from_seed(seed);
        let stem = format!("r{}", stream.below(1_000_000)?);
        let mut bytes = stem.clone().into_bytes();
        bytes.push(0xff);
        let odd = root.join(OsStr::from_bytes(&bytes));
        let lossy = root.join(format!("{stem}\u{fffd}"));
        std::fs::create_dir(&lossy)?;
        // A volume that holds only UTF-8 names (APFS) refuses to make it at all.
        let made = std::fs::create_dir(&odd).is_ok();
        let got = prepared.ledger.set_tenant_repo_root(tenant, &odd);
        assert!(
            matches!(got, Err(ExecError::RepoRoot { ref repo, ref cause })
                if *repo == odd
                    && (!made || cause.kind() == std::io::ErrorKind::InvalidData)),
            "seed {seed}: {got:?}"
        );
        let remote = prepared
            .ledger
            .authorized_repo(tenant, &state, &lossy, false);
        assert!(
            matches!(remote, Err(ExecError::RepoNotAllowed { .. })),
            "seed {seed}: a root nobody provisioned admits {remote:?}"
        );
    }
    Ok(())
}
