//! The read allowlist of a confined command (larry#498): the system, the `PATH`
//! directories that neither touch the state directory nor are or hold the person's home, and
//! nothing else. The reference here says which entries grant, and every seed draws a `PATH`
//! of hostile entries against it. The bound is the estate's `LandlockRules::MAX_RULES`
//! (larry#382). Sources: CWE-22, CWE-250, CWE-426 (untrusted search path), landlock(7).

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;

use lgwks_runtime::rt::process::LandlockRules;
use lgwks_std::seeded::Seeded;

use super::super::{MAX_READ_ROOTS, bounded, read_roots};
use super::{Confine, ConfineError, Platform, Reach, reach};
use crate::executor::sim_tree::scratch;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds of the drawn `PATH`.
const SEEDS: u64 = 256;

/// One drawn entry and whether it grants a read root.
const ENTRIES: [(&str, bool); 12] = [
    ("tools", true),
    ("tools/bin", true),
    ("other", true),
    ("person/bin", true),
    ("link-to-tools", true),
    ("person", false),
    (".", false),
    ("state", false),
    ("state/ws", false),
    ("absent", false),
    ("a-file", false),
    ("link-to-person", false),
];

/// For every seed a `PATH` of drawn entries grants exactly what the reference says: a
/// toolchain directory, inside the home too, and never the home, an ancestor of it, the state
/// directory, anything beneath or above it, a file or a name that is not there. A link grants
/// where it points, a relative entry and `/` grant nothing, and nothing granted lies beneath
/// another grant.
#[test]
fn sim_confine_a_path_grants_toolchains_and_never_the_home_or_the_state() -> TestResult {
    let root = scratch("allowlist")?;
    let root = std::fs::canonicalize(&root)?;
    for directory in ["tools/bin", "other", "person/bin", "state/ws"] {
        std::fs::create_dir_all(root.join(directory))?;
    }
    std::fs::write(root.join("a-file"), b"")?;
    std::os::unix::fs::symlink(root.join("tools"), root.join("link-to-tools"))?;
    std::os::unix::fs::symlink(root.join("person"), root.join("link-to-person"))?;
    let state = root.join("state");
    let home = root.join("person").display().to_string();
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let mut entries = vec![String::from("/"), String::from("tools")];
        let mut want = BTreeSet::new();
        for _ in 0..rng.index(8)? {
            let (name, grants) = *ENTRIES.get(rng.index(ENTRIES.len())?).ok_or("an entry")?;
            let entry = root.join(name);
            if grants {
                want.insert(std::fs::canonicalize(&entry)?);
            }
            entries.push(entry.display().to_string());
        }
        let nested = root.join("tools/bin");
        if want.contains(&root.join("tools")) {
            want.remove(&nested);
        }
        let path_env = entries.join(":");
        let granted = read_roots(
            &[],
            &state,
            Reach {
                path_env: &path_env,
                home: Some(&home),
                network: false,
                key: None,
            },
        )?;
        assert_eq!(
            granted,
            want.into_iter().collect::<Vec<PathBuf>>(),
            "seed {seed}: {path_env}"
        );
    }
    Ok(())
}

/// A `PATH` directory named `bin` grants the `lib` beside it, where a toolchain keeps the
/// libraries its programs load (larry#905, ADR 0249), under the guards a `PATH` entry has: a
/// `lib` that is missing, a file, or a link to the home or the state directory grants nothing,
/// and a directory not named `bin` grants no sibling.
#[test]
fn sim_confine_a_bin_grants_its_sibling_lib_and_never_the_home_or_the_state() -> TestResult {
    let root = std::fs::canonicalize(scratch("sibling-lib")?)?;
    for directory in [
        "rust/bin",
        "rust/lib",
        "bare/bin",
        "flat/bin",
        "evil/bin",
        "near/bin",
        "tools/sbin",
        "tools/lib",
        "person",
        "state/ws",
    ] {
        std::fs::create_dir_all(root.join(directory))?;
    }
    std::fs::write(root.join("flat/lib"), b"a file")?;
    std::os::unix::fs::symlink(root.join("person"), root.join("evil/lib"))?;
    std::os::unix::fs::symlink(root.join("state/ws"), root.join("near/lib"))?;
    let entries = [
        "rust/bin",
        "bare/bin",
        "flat/bin",
        "evil/bin",
        "near/bin",
        "tools/sbin",
    ];
    let path_env = entries
        .iter()
        .map(|entry| root.join(entry).display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let home = root.join("person").display().to_string();
    let granted = read_roots(
        &[],
        &root.join("state"),
        Reach {
            path_env: &path_env,
            home: Some(&home),
            network: false,
            key: None,
        },
    )?;
    let mut want: Vec<PathBuf> = entries.iter().map(|entry| root.join(entry)).collect();
    want.push(root.join("rust/lib"));
    want.sort();
    assert_eq!(granted, want, "{path_env}");
    Ok(())
}

/// A system directory that holds the state directory, or lies beneath it, is refused by name,
/// and one that is not there is passed over. A home that does not resolve still bars the
/// directory it names.
#[test]
fn sim_confine_a_state_in_a_system_directory_is_refused() -> TestResult {
    let root = scratch("exposed")?;
    let root = std::fs::canonicalize(&root)?;
    let state = root.join("system/state");
    std::fs::create_dir_all(state.join("ws"))?;
    for system in [root.join("system"), state.join("ws")] {
        let named = system.display().to_string();
        match read_roots(&[&named], &state, reach(false)) {
            Err(ConfineError::StateExposed {
                root: exposed,
                state: named_state,
            }) => assert_eq!((exposed, named_state), (system, state.clone())),
            other => return Err(format!("{named}: {other:?}").into()),
        }
    }
    let absent = root.join("absent").display().to_string();
    let granted = read_roots(&[&absent], &state, reach(false))?;
    assert!(
        !granted.iter().any(|path| path.starts_with(&root)),
        "{granted:?}"
    );
    let beside = root.join("beside");
    std::fs::create_dir(&beside)?;
    let home = beside.join("not-made-yet").display().to_string();
    let path_env = beside.display().to_string();
    let reach = Reach {
        path_env: &path_env,
        home: Some(&home),
        network: false,
        key: None,
    };
    assert_eq!(read_roots(&[], &state, reach)?, Vec::<PathBuf>::new());
    Ok(())
}

/// The host's journal key file is no read root's (larry#744, ADR 0193): a `PATH` directory
/// that holds it, at any depth, grants nothing, and neither does a `bin` whose sibling `lib`
/// holds it; a system directory that holds it is refused by name, before any command runs.
/// Without this, an approved command reads the key and sends it out over a granted network.
#[test]
fn sim_confine_no_read_root_holds_the_journal_key() -> TestResult {
    let root = std::fs::canonicalize(scratch("journal-key")?)?;
    for directory in [
        "keys/bin",
        "deep/bin",
        "deep/lib/larry",
        "tools",
        "system/larry",
    ] {
        std::fs::create_dir_all(root.join(directory))?;
    }
    let state = root.join("state");
    for (seed, key) in [
        root.join("keys/bin/journal.key"),
        root.join("keys/journal.key"),
        root.join("deep/lib/larry/journal.key"),
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::write(&key, format!("key {seed}"))?;
        let path_env = [
            &root.join("keys/bin"),
            &root.join("deep/bin"),
            &root.join("tools"),
        ]
        .map(|entry| entry.display().to_string())
        .join(":");
        let granted = read_roots(
            &[],
            &state,
            Reach {
                path_env: &path_env,
                home: None,
                network: true,
                key: Some(&key),
            },
        )?;
        assert!(
            !granted.iter().any(|root| key.starts_with(root)),
            "seed {seed}: {} is readable through {granted:?}",
            key.display()
        );
        assert!(
            granted.contains(&root.join("tools")),
            "seed {seed}: {granted:?}"
        );
        std::fs::remove_file(&key)?;
    }
    let held = root.join("system/larry/journal.key");
    std::fs::write(&held, b"key")?;
    let system = root.join("system").display().to_string();
    let reach = Reach {
        path_env: "",
        home: None,
        network: false,
        key: Some(&held),
    };
    match read_roots(&[&system], &state, reach) {
        Err(ConfineError::KeyExposed { root: exposed, key }) => {
            assert_eq!((exposed, key), (root.join("system"), held));
            Ok(())
        }
        other => Err(format!("{system}: {other:?}").into()),
    }
}

/// At the bound the allowlist holds and one past it is refused typed with both counts; the
/// bound is the estate's allowlist less the five fixed rules (larry#382).
#[test]
fn sim_confine_read_roots_stay_under_their_bound() -> TestResult {
    let roots = vec![PathBuf::from("/a"); 15];
    assert_eq!(bounded(roots.clone(), 15)?.len(), 15);
    assert!(matches!(
        bounded(roots, 14),
        Err(ConfineError::TooManyRoots {
            roots: 15,
            bound: 14
        })
    ));
    assert_eq!(
        MAX_READ_ROOTS.checked_add(5),
        Some(LandlockRules::MAX_RULES),
        "the bound is the estate's, less the fixed rules"
    );
    Ok(())
}

/// Directories and files the fake home folder holds beside `.gitconfig`, each.
const HALF: usize = 250;

/// A state directory under a home folder of 501 entries is confined by as many rules as one
/// under an empty home: the home is never listed, so its crowd neither fills the allowlist nor
/// becomes readable, `.gitconfig` included (larry#382, larry#498).
#[test]
fn sim_confine_a_crowded_home_is_never_read() -> TestResult {
    let root = scratch("crowded-home")?;
    let root = std::fs::canonicalize(&root)?;
    let home = root.join("person");
    let state = home.join(".local").join("state").join("larry");
    let tree = state.join("ws").join("t").join("tree");
    let tmp = state.join("ws").join("t").join("tmp");
    for directory in [&tree, &tmp] {
        std::fs::create_dir_all(directory)?;
    }
    let rules = || -> Result<usize, ConfineError> {
        let confine = Confine::new(Platform::Linux, &state, &tree, &tmp, reach(false))?;
        Ok(confine.wrap(&[]).len())
    };
    let empty = rules()?;
    for entry in 0..HALF {
        std::fs::create_dir_all(home.join(format!(".cache-{entry}")))?;
        std::fs::write(home.join(format!(".rc-{entry}")), b"rc")?;
    }
    std::fs::write(home.join(".gitconfig"), b"private")?;
    assert_eq!(rules()?, empty, "the home's entries are no rules");
    let argv = Confine::new(Platform::Linux, &state, &tree, &tmp, reach(false))?.wrap(&[]);
    let home_text = home.display().to_string();
    let beneath_home: Vec<&String> = argv
        .iter()
        .filter(|word| word.starts_with("path-beneath:") && word.contains(&home_text))
        .collect();
    assert_eq!(
        beneath_home.len(),
        3,
        "only the copy, its tree and its scratch directory: {beneath_home:?}"
    );
    let mut errors = std::io::stderr().lock();
    writeln!(
        errors,
        "{{\"metric\":\"read_rules\",\"home_entries\":{},\"argv_words\":{}}}",
        HALF.saturating_mul(2).saturating_add(1),
        argv.len()
    )?;
    assert!(!argv.iter().any(|word| word.ends_with(".gitconfig")));
    Ok(())
}
