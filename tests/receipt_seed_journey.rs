//! The receipt signing seed through the shipped `larry` (larry#501, ADR 0198): nobody
//! who reads the state directory finds it, a copy of that directory on a host with
//! another key is refused, and a rotation keeps every earlier receipt answering.
//!
//! Source: CWE-312 (cleartext storage of sensitive information), CWE-522, RFC 8032
//! (ed25519: the 32-byte seed is the private key) and NIST SP 800-57 part 1 (a retired
//! key still verifies). Requirement proved: the state directory alone signs nothing.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/origin.rs"]
mod origin;

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use larry_cli::{spawn_larry_args, stderr_of};
use lgwks_std::seeded::Seeded;
use lgwks_std::sign::SecretKey;
use origin::{TempDir, fixture};

/// What every test here returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Fewer distinct bytes than this in 32 is text or padding, never a drawn seed: 32 random
/// bytes hold about thirty, and under this floor less than once in a thousand million.
const DISTINCT_FLOOR: usize = 24;
/// The most entries a walk of one fixture's state directory visits.
const MAX_ENTRIES: usize = 4096;

/// One host: its key file, in a directory of its own.
struct Host {
    /// Keeps the directory alive.
    _directory: TempDir,
    /// The key file, made by the first run that signs.
    key: PathBuf,
}

impl Host {
    /// A host that holds no key yet.
    fn new() -> Result<Host, Box<dyn Error>> {
        let directory = TempDir::new()?;
        let key = directory.path().join("host.key");
        Ok(Host {
            _directory: directory,
            key,
        })
    }

    /// Runs `larry` on this host over `state` as `tenant`, with `input` on stdin.
    fn run(
        &self,
        args: &[&str],
        state: &Path,
        tenant: &str,
        input: &[u8],
    ) -> Result<Output, Box<dyn Error>> {
        let env: [(&str, &OsStr); 3] = [
            ("LARRY_STATE_DIR", state.as_os_str()),
            ("LARRY_JOURNAL_KEY_FILE", self.key.as_os_str()),
            ("LARRY_TENANT", OsStr::new(tenant)),
        ];
        Ok(spawn_larry_args(args, &env, input)?.wait_with_output()?)
    }

    /// The stdout of a command that must succeed.
    fn ran(
        &self,
        args: &[&str],
        state: &Path,
        tenant: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let output = self.run(args, state, tenant, input)?;
        if output.status.code() != Some(0) {
            return Err(format!("larry {args:?} as {tenant:?}: {}", stderr_of(&output)).into());
        }
        Ok(output.stdout)
    }

    /// The public key `larry key` prints.
    fn public_key(&self, state: &Path, tenant: &str) -> Result<[u8; 32], Box<dyn Error>> {
        let printed = String::from_utf8(self.ran(&["key"], state, tenant, b"")?)?;
        let mut public = [0_u8; 32];
        lgwks_std::hex::decode_into(printed.trim_end(), &mut public)?;
        Ok(public)
    }
}

/// A refusal exits 1 with exactly one stderr line naming `needle`.
fn assert_refused(output: &Output, needle: &str) {
    let stderr = stderr_of(output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a refusal exits 1: {stderr:?}"
    );
    assert_eq!(stderr.lines().count(), 1, "one stderr line: {stderr:?}");
    assert!(stderr.contains(needle), "{stderr:?} must name {needle}");
}

/// A task over `repo` that runs `true`, with `extra` members.
fn task(repo: &Path, extra: &str) -> String {
    format!(
        r#"{{"repo":"{}","base":"HEAD","acceptance":[["true"]]{extra}}}"#,
        repo.display()
    )
}

/// The first place under `directory` where 32 bytes seed one of `publics`: what a reader
/// of the directory needs to sign as that tenant.
fn seed_found(
    directory: &Path,
    publics: &BTreeSet<[u8; 32]>,
) -> Result<Option<(PathBuf, usize)>, Box<dyn Error>> {
    let mut waiting = vec![directory.to_path_buf()];
    let mut visited = 0_usize;
    while let Some(next) = waiting.pop() {
        for entry in fs::read_dir(&next)? {
            let entry = entry?;
            visited = visited.saturating_add(1);
            if visited > MAX_ENTRIES {
                return Err("the state directory is past the walk's bound".into());
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                waiting.push(entry.path());
                continue;
            }
            if kind.is_symlink() {
                continue;
            }
            let bytes = fs::read(entry.path())?;
            for (offset, window) in bytes.windows(32).enumerate() {
                if window.iter().collect::<BTreeSet<_>>().len() < DISTINCT_FLOOR {
                    continue;
                }
                let seed = <[u8; 32]>::try_from(window)?;
                if publics.contains(&SecretKey::from_seed(seed).public_key().to_bytes()) {
                    return Ok(Some((entry.path(), offset)));
                }
            }
        }
    }
    Ok(None)
}

#[test]
fn sim_a_reader_of_the_state_directory_finds_no_receipt_seed() -> TestResult {
    // The scan finds a seed that is there, so a clean answer below means something.
    let control = TempDir::new()?;
    let mut planted = [0_u8; 32];
    let mut next = 11_u8;
    for byte in &mut planted {
        *byte = next;
        next = next.wrapping_add(37);
    }
    fs::write(
        control.path().join("held"),
        [b"head".as_slice(), planted.as_slice()].concat(),
    )?;
    let held = BTreeSet::from([SecretKey::from_seed(planted).public_key().to_bytes()]);
    assert!(
        seed_found(control.path(), &held)?.is_some(),
        "the scan finds a planted seed"
    );

    let (state, origin) = fixture()?;
    let host = Host::new()?;
    let mut seeded = Seeded::from_seed(0x0501);
    let tenants = [
        format!("first-{}", seeded.below(1_000_000)?),
        format!("second-{}", seeded.below(1_000_000)?),
    ];
    let document = task(origin.path(), "");
    let mut publics = BTreeSet::new();
    let mut receipts = Vec::new();
    for tenant in &tenants {
        for rotated in [false, true] {
            if rotated {
                host.ran(&["key", "rotate"], state.path(), tenant, b"")?;
            }
            let sealed = host.ran(&["exec"], state.path(), tenant, document.as_bytes())?;
            receipts.push((tenant, sealed));
            publics.insert(host.public_key(state.path(), tenant)?);
        }
    }
    assert_eq!(
        publics.len(),
        4,
        "two tenants and their rotations hold four keys"
    );
    assert_eq!(
        seed_found(state.path(), &publics)?,
        None,
        "no byte of the state directory signs for any tenant"
    );
    for &(tenant, ref sealed) in &receipts {
        host.ran(&["verify"], state.path(), tenant, sealed)?;
    }
    Ok(())
}

#[test]
fn sim_a_state_directory_copied_to_another_host_is_refused_typed() -> TestResult {
    let (state, origin) = fixture()?;
    let first = Host::new()?;
    let second = Host::new()?;
    let document = task(origin.path(), "");
    let sealed = first.ran(&["exec"], state.path(), "", document.as_bytes())?;

    let copied = TempDir::new()?;
    for entry in fs::read_dir(state.path())? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            fs::copy(entry.path(), copied.path().join(entry.file_name()))?;
        }
    }

    // A read on a host with no key refuses and makes none.
    for (args, input) in [(["verify"], sealed.as_slice()), (["key"], &[][..])] {
        let refused = second.run(&args, copied.path(), "", input)?;
        assert_refused(&refused, "LARRY_JOURNAL_KEY_FILE");
        assert!(!second.key.try_exists()?, "{args:?} made no key");
    }
    // A run makes the host's own key, which did not write these rows.
    let refused = second.run(&["exec"], copied.path(), "", document.as_bytes())?;
    assert_refused(&refused, "was not made under this host's key");
    let refused = second.run(&["verify"], copied.path(), "", &sealed)?;
    assert_refused(&refused, "was not made under this host's key");
    // The same copy under the key that wrote it is whole.
    first.ran(&["verify"], copied.path(), "", &sealed)?;

    // The operator's way on without that key: a new id, and the old one stays refused.
    second.ran(&["key", "rotate"], copied.path(), "", b"")?;
    let after = second.ran(&["exec"], copied.path(), "", document.as_bytes())?;
    second.ran(&["verify"], copied.path(), "", &after)?;
    let refused = second.run(&["verify"], copied.path(), "", &sealed)?;
    assert_refused(&refused, "was not made under this host's key");
    Ok(())
}

#[test]
fn sim_a_keyed_retry_after_a_rotation_answers_from_its_record() -> TestResult {
    let (state, origin) = fixture()?;
    let host = Host::new()?;
    let document = task(origin.path(), r#","idempotency_key":"retry-over-rotation""#);
    let first = host.ran(&["exec"], state.path(), "", document.as_bytes())?;
    host.ran(&["key", "rotate"], state.path(), "", b"")?;
    let retried = host.ran(&["exec"], state.path(), "", document.as_bytes())?;
    assert_eq!(
        retried, first,
        "the retry answers with the record its first key sealed"
    );
    Ok(())
}
