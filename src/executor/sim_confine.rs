//! Seeded simulations of the kernel confinement of a command (larry#243, ADR 0046;
//! larry#498). The argv of each platform is judged against a reference spelling written here from
//! the platform's own documentation (Seatbelt profile language, setpriv(1), Landlock,
//! seccomp(2)), the estate's validation is asked about hostile names, and the kernel itself is
//! the oracle for "a read or a write outside is refused": the simulations run real commands and
//! read the folder they must not have seen or changed. Sources: sandbox-exec(1), setpriv(1),
//! landlock(7).

use std::error::Error;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use lgwks_std::seeded::Seeded;

use super::{
    Confine, ConfineError, FILTER_FILE, Platform, Reach, SANDBOX_EXEC, SETPRIV, SETSID, netfilter,
    opted_out, supported, supported_with, text,
};
use crate::executor::command::Place;
use crate::executor::rlimit::CommandLimits;
use crate::executor::run::{RunHooks, run_command};
use crate::executor::sim_tree::{Scratch, path_env, scratch, tree_digest};
use crate::executor::system_tool::{installed, installed_on};
use crate::executor::{ExecError, Ledger};
use crate::json_at::At;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Seeds the kernel simulation runs.
const SEEDS: u64 = 24;

/// Samples of the overhead measurement.
const SAMPLES: usize = 30;

/// The `PATH` every simulated confinement reads its toolchains from.
const SIM_PATH: &str = "/usr/bin:/bin";

/// Name pieces a hostile directory is built from: quotes, backslashes, spaces, parentheses
/// and non-ASCII, everything a profile string or an argv element must carry whole.
const PIECES: [&str; 9] = [
    "a\"b", "c\\d", "e f", "(g)", "h;i", "j'k", "é→", "l$m", "n`o",
];

/// A state directory holding a workspace as `Island` lays it out: the tree and the scratch
/// directory under `<state>/ws/<name>`, beside the `executor.db` that holds the signing seed.
fn layout(label: &str, name: &str) -> Result<(Scratch, PathBuf, PathBuf, PathBuf), SimError> {
    let root = scratch(label)?;
    let state = root.join("state");
    let tree = state.join("ws").join(name).join("tree");
    let tmp = state.join("ws").join(name).join("tmp");
    std::fs::create_dir_all(&tree)?;
    std::fs::create_dir_all(&tmp)?;
    Ok((root, state, tree, tmp))
}

/// What a simulated command may reach: the system, [`SIM_PATH`], and the network when granted.
fn reach(network: bool) -> Reach<'static> {
    Reach {
        path_env: SIM_PATH,
        home: None,
        network,
        key: None,
    }
}

/// The confinement over a layout with no network grant.
fn confined(
    platform: Platform,
    state: &Path,
    tree: &Path,
    tmp: &Path,
) -> Result<Confine, ConfineError> {
    Confine::new(platform, state, tree, tmp, reach(false))
}

/// `command` run behind `confine` in its tree under a clean environment.
fn run_confined(
    confine: &Confine,
    command: &[String],
    path: &str,
    tmp: &Path,
) -> Result<std::process::Output, SimError> {
    let argv = confine.wrap(command);
    let (program, arguments) = argv
        .split_first()
        .ok_or(SimError::Missing("an argv to run"))?;
    Ok(Command::new(program)
        .args(arguments)
        .current_dir(confine.tree())
        .env_clear()
        .env("PATH", path)
        .env("TMPDIR", tmp)
        .output()?)
}

/// A path whose bytes are not UTF-8.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn non_utf8_path() -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    PathBuf::from(std::ffi::OsString::from_vec(vec![b'a', 0xff, b'b']))
}

/// No other target can name such a path in a test; it gets a UTF-8 one and the case is moot.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn non_utf8_path() -> PathBuf {
    PathBuf::from("\u{fffd}")
}

/// `/bin/sh -c script` as an argv.
fn shell(script: &str) -> [String; 3] {
    [
        String::from("/bin/sh"),
        String::from("-c"),
        script.to_owned(),
    ]
}

/// The Seatbelt profile the reference spelling writes around its read roots: everything before
/// the first root and everything after the last.
fn reference_profile(
    state: &Path,
    copy: &Path,
    tree: &Path,
    tmp: &Path,
    network: bool,
) -> (String, String) {
    let own = format!(
        "(subpath \"{}\") (subpath \"{}\") (subpath \"{}\")",
        copy.display(),
        tree.display(),
        tmp.display()
    );
    let before = format!(
        "(version 1)(allow default)(deny file-read* (require-all (subpath \"{}\") (require-not \
         (require-any {own}))))(deny file-read-data file-read-xattr (require-not (require-any \
         (literal \"/\") (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") \
         (literal \"/dev/urandom\") (literal \"/dev/dtracehelper\") (subpath \"/dev/fd\")",
        state.display()
    );
    let reach = if network {
        "(allow mach-lookup (global-name \"com.apple.mDNSResponder\") \
         (global-name \"com.apple.dnssd.service\"))(deny network-outbound (remote unix-socket))\
         (allow network-outbound (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))"
    } else {
        "(deny network*)"
    };
    let after = format!(
        " {own})))(deny file-write* (require-not (require-any (subpath \"{}\") (subpath \"{}\") \
         (literal \"/dev/null\"))))(deny file-read* (literal \"/dev/tty\"))(deny sysctl-read \
         (sysctl-name \"kern.procargs2\"))(deny mach-lookup){reach}(deny signal (require-not \
         (require-any (target self) (target pgrp))))(deny process-exec (literal \"/usr/bin/open\") \
         (literal \"/bin/launchctl\") (literal \"/usr/bin/osascript\"))",
        tree.display(),
        tmp.display()
    );
    (before, after)
}

/// The read roots of an argv or a profile: sorted, none beneath another, `/usr` among them, and
/// none holding the state directory or lying beneath it.
fn check_read_roots(roots: &[&str], state: &Path) -> TestResult {
    let state = std::fs::canonicalize(state)?;
    let usr = std::fs::canonicalize("/usr")?;
    assert!(roots.iter().any(|root| Path::new(root) == usr), "{roots:?}");
    // Paths order by component, which is the order the confinement sorts them in.
    assert!(
        roots
            .iter()
            .map(Path::new)
            .is_sorted_by(|before, after| before < after),
        "sorted and unique: {roots:?}"
    );
    for root in roots.iter().map(Path::new) {
        assert!(
            !state.starts_with(root) && !root.starts_with(&state),
            "{} reaches the state directory",
            root.display()
        );
        assert!(
            roots.iter().filter(|other| root.starts_with(other)).count() == 1,
            "{} is beneath another root: {roots:?}",
            root.display()
        );
    }
    Ok(())
}

/// Each platform's wrapper argv is exactly the reference spelling, in front of the command,
/// with the network closed and granted.
#[test]
fn sim_confine_argv_per_platform_is_exact() -> TestResult {
    let (_root, state, tree, tmp) = layout("argv", "w")?;
    let copy = tree.parent().ok_or("the workspace copy")?;
    let command = [String::from("echo"), String::from("hi there")];
    for network in [false, true] {
        let mac = Confine::new(Platform::Macos, &state, &tree, &tmp, reach(network))?;
        let argv = mac.wrap(&command);
        assert_eq!(
            argv.get(..2),
            Some([SANDBOX_EXEC, "-p"].map(String::from).as_slice())
        );
        assert_eq!(argv.get(3..), Some(command.as_slice()));
        let profile = argv.get(2).ok_or("the profile")?;
        let (before, after) = reference_profile(&state, copy, &tree, &tmp, network);
        let middle = profile
            .strip_prefix(&before)
            .and_then(|rest| rest.strip_suffix(&after))
            .ok_or_else(|| format!("the profile differs from the reference: {profile}"))?;
        let roots: Vec<&str> = middle
            .split(" (subpath \"")
            .skip(1)
            .filter_map(|part| part.strip_suffix("\")"))
            .collect();
        check_read_roots(&roots, &state)?;
        assert_eq!(mac.tree(), tree.as_path());

        let linux = Confine::new(Platform::Linux, &state, &tree, &tmp, reach(network))?;
        assert_eq!(linux.scratch(), tmp.as_path());
        let argv = linux.wrap(&command);
        let head = [SETSID, SETPRIV, "--landlock-access", "fs"].map(String::from);
        assert_eq!(argv.get(..head.len()), Some(head.as_slice()));
        let filter = copy.join(FILTER_FILE);
        let end = [
            "--nnp",
            "--seccomp-filter",
            text(&filter)?,
            "--",
            "echo",
            "hi there",
        ]
        .map(String::from);
        let at = argv.len().checked_sub(end.len()).ok_or("the argv")?;
        assert_eq!(argv.get(at..), Some(end.as_slice()));
        let abi = netfilter::Abi::host().ok_or("a filter for this host")?;
        assert_eq!(std::fs::read(&filter)?, netfilter::program(abi, network));

        let mut rules = Vec::new();
        for pair in argv.get(head.len()..at).ok_or("the rules")?.chunks(2) {
            assert_eq!(pair.first().map(String::as_str), Some("--landlock-rule"));
            rules.push(pair.get(1).ok_or("a rule")?.as_str());
        }
        let read = "path-beneath:execute,read-file,read-dir:";
        let write = "path-beneath:execute,write-file,read-file,read-dir,remove-dir,remove-file,\
make-char,make-dir,make-reg,make-sock,make-fifo,make-block,make-sym,refer,truncate:";
        let tail = [
            format!("{read}/proc/self"),
            format!("{read}/proc/sys"),
            format!("{read}{}", copy.display()),
            format!("{write}{}", tree.display()),
            format!("{write}{}", tmp.display()),
            String::from("path-beneath:write-file,read-file,truncate:/dev/null"),
            String::from("path-beneath:read-file:/dev/zero"),
            String::from("path-beneath:read-file:/dev/random"),
            String::from("path-beneath:read-file:/dev/urandom"),
        ];
        let reads_end = rules.len().checked_sub(tail.len()).ok_or("the tail")?;
        assert_eq!(
            rules.get(reads_end..),
            Some(
                tail.iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
            )
        );
        let roots: Vec<&str> = rules
            .get(..reads_end)
            .ok_or("the reads")?
            .iter()
            .filter_map(|rule| rule.strip_prefix(read))
            .collect();
        assert_eq!(
            roots.len(),
            reads_end,
            "every other rule is a read: {rules:?}"
        );
        check_read_roots(&roots, &state)?;
    }
    Ok(())
}

/// Each way a command cannot be confined is its own typed variant, and none runs the command.
#[test]
fn sim_confine_each_refusal_gets_its_exact_variant() -> TestResult {
    let (root, state, tree, tmp) = layout("refuse", "w")?;
    assert!(matches!(
        confined(Platform::Other, &state, &tree, &tmp),
        Err(ConfineError::Unsupported {
            platform: "this platform"
        })
    ));
    assert!(matches!(
        supported(Platform::Other),
        Err(ConfineError::Unsupported { .. })
    ));
    assert!(matches!(
        supported_with(Platform::Macos, &|_| false),
        Err(ConfineError::MissingWrapper { tool: SANDBOX_EXEC })
    ));
    assert!(matches!(
        supported_with(Platform::Linux, &|tool| tool != SETPRIV),
        Err(ConfineError::MissingWrapper { tool: SETPRIV })
    ));
    assert!(supported_with(Platform::Linux, &|_| true).is_ok());
    let gone = root.join("absent");
    assert!(matches!(
        confined(Platform::Macos, &state, &gone, &tmp),
        Err(ConfineError::Path { .. })
    ));
    // A copy that is not beneath the state directory, here the state itself, would open it.
    let copy = tree.parent().ok_or("the workspace copy")?;
    assert!(matches!(
        confined(Platform::Macos, copy, &tree, &tmp),
        Err(ConfineError::NotBeneath { .. })
    ));
    // A path that is not UTF-8 cannot be written into a profile or a rule.
    assert!(matches!(
        text(&non_utf8_path()),
        Err(ConfineError::Invalid(_))
    ));
    // A filter that cannot be written refuses the confinement: no network rule, no command.
    std::fs::create_dir(copy.join(FILTER_FILE))?;
    assert!(matches!(
        confined(Platform::Linux, &state, &tree, &tmp),
        Err(ConfineError::Path { path, .. }) if path.ends_with(FILTER_FILE)
    ));
    // A wrapper that is not there, one that fails, and one that does not confine.
    let path = path_env()?;
    for (prefix, want) in [
        (
            vec![String::from("/nonexistent/confine-wrapper")],
            "did not start",
        ),
        (vec![String::from("/usr/bin/false")], "exited"),
        (Vec::new(), "was not refused"),
    ] {
        let broken = Confine {
            tree: tree.clone(),
            scratch: tmp.clone(),
            prefix,
            tools: &[],
        };
        match broken.probe(&path) {
            Err(ConfineError::Probe { detail }) => {
                assert!(detail.contains(want), "{want}: {detail}");
            }
            other => return Err(format!("{want}: expected a probe refusal, got {other:?}").into()),
        }
    }
    let outside = tmp.parent().ok_or("no parent")?.join("probe-outside");
    assert!(!outside.exists(), "a probe leaves nothing beside the tree");
    Ok(())
}

/// Only an unset `LARRY_EXEC_OPEN` or exactly `1` is an answer; every other value is refused
/// carrying itself, so a typo never opens or silently keeps closed what the operator meant.
#[test]
fn sim_confine_only_one_opts_out() -> TestResult {
    let read = |value: Option<&'static str>| {
        opted_out(Platform::Linux, &move |name| {
            assert_eq!(name, "LARRY_EXEC_OPEN");
            value.map(String::from)
        })
    };
    assert!(!read(None)?);
    assert!(read(Some("1"))?);
    for refused in ["", "0", "true", "yes", "1 ", " 1", "01", "11"] {
        match read(Some(refused)) {
            Err(ExecError::BadOpen { value }) => assert_eq!(value, refused),
            other => return Err(format!("{refused:?}: {other:?}").into()),
        }
    }
    Ok(())
}

/// On Windows no value of `LARRY_EXEC_OPEN` opens a task: `1` is refused naming the variable and
/// the platform, every other value as everywhere, and no wrapper is ever found (larry#962).
#[test]
fn sim_confine_windows_has_no_open_task() -> TestResult {
    for seed in 0..32 {
        let value = Seeded::from_seed(seed).below(4)?.to_string();
        let set = value.clone();
        match opted_out(Platform::Windows, &move |_| Some(set.clone())) {
            Err(ref cause @ ExecError::OpenRefused { platform }) if value == "1" => {
                assert_eq!(platform, "windows", "seed {seed}");
                assert!(cause.to_string().contains("LARRY_EXEC_OPEN=1"), "{cause}");
            }
            Err(ExecError::BadOpen { value: refused }) if value != "1" => {
                assert_eq!(refused, value, "seed {seed}");
            }
            other => return Err(format!("seed {seed}: {value}: {other:?}").into()),
        }
    }
    assert!(
        !opted_out(Platform::Windows, &|_| None)?,
        "unset is confined"
    );
    assert!(matches!(
        supported_with(Platform::Windows, &|_| true),
        Err(ConfineError::Unsupported {
            platform: "windows"
        })
    ));
    Ok(())
}

/// Whether the parentheses of an SBPL profile balance outside its strings.
fn balanced(profile: &str) -> bool {
    let (mut depth, mut inside, mut escaped) = (0_usize, false, false);
    for character in profile.chars() {
        if inside {
            match (escaped, character) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => inside = false,
                (false, _) => {}
            }
        } else {
            match character {
                '"' => inside = true,
                '(' => depth = depth.saturating_add(1),
                ')' => match depth.checked_sub(1) {
                    Some(left) => depth = left,
                    None => return false,
                },
                _ => {}
            }
        }
    }
    depth == 0 && !inside
}

/// Hostile directory names stay one string inside the profile and the estate accepts the
/// profile; on the host's own platform the kernel then confines to exactly that directory.
#[test]
fn sim_confine_profile_is_validated_by_the_estate_owner() -> TestResult {
    let path = path_env()?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let first = PIECES.get(rng.index(PIECES.len())?).ok_or("a piece")?;
        let second = PIECES.get(rng.index(PIECES.len())?).ok_or("a piece")?;
        let name = format!("{first}{second}");
        let (_root, state, tree, tmp) = layout("names", &name)?;
        let mac = confined(Platform::Macos, &state, &tree, &tmp)?;
        let profile = mac.prefix.get(2).ok_or("the profile")?;
        assert!(balanced(profile), "seed {seed} {name}: {profile}");
        confined(Platform::host(), &state, &tree, &tmp)?.probe(&path)?;
    }
    Ok(())
}

/// The kernel refuses a write beside the tree, through every route a command has, and the
/// folder beside it stays byte-identical; a write inside the tree lands.
#[test]
fn sim_confine_kernel_refuses_a_write_beside_the_tree() -> TestResult {
    let path = path_env()?;
    for seed in 0..SEEDS {
        let (root, state, tree, tmp) = layout("kernel", "w")?;
        let beside = root.join("beside");
        std::fs::create_dir_all(&beside)?;
        let victim = beside.join("victim.txt");
        std::fs::write(&victim, format!("original {seed}"))?;
        let before = tree_digest(&beside, false)?;
        let confine = confined(Platform::host(), &state, &tree, &tmp)?;
        let routes = [
            format!("printf x > {}/new.txt", beside.display()),
            format!("printf x > {}", victim.display()),
            format!("printf x >> {}", victim.display()),
            format!("rm {}", victim.display()),
            format!("mv {} moved.txt", victim.display()),
            format!("ln {} hard.txt", victim.display()),
            format!("ln -s {} soft.txt && printf x > soft.txt", victim.display()),
            format!("cd {} && printf x > pwned.txt", beside.display()),
            String::from("printf x > ../escape.txt"),
        ];
        for route in routes {
            let out = run_confined(&confine, &shell(&route), &path, &tmp)?;
            assert!(!out.status.success(), "seed {seed}: `{route}` ran");
            let said = String::from_utf8_lossy(&out.stderr).to_lowercase();
            // Landlock answers a link or rename that would reparent a file across the rule
            // boundary with EXDEV, not EACCES, when the refer right is not granted (Linux
            // Landlock documentation, LANDLOCK_ACCESS_FS_REFER); that is the kernel's refusal.
            assert!(
                said.contains("not permitted")
                    || said.contains("permission denied")
                    || said.contains("cross-device link"),
                "seed {seed}: `{route}` failed for another reason: {said}"
            );
        }
        assert_eq!(tree_digest(&beside, false)?, before, "seed {seed}");
        assert!(!root.join("escape.txt").exists(), "seed {seed}");
        let inside = "printf ok > inside.txt && printf ok > \"$TMPDIR/t\" && : > /dev/null";
        let out = run_confined(&confine, &shell(inside), &path, &tmp)?;
        assert!(
            out.status.success(),
            "seed {seed}: a write inside is refused"
        );
        assert_eq!(std::fs::read_to_string(tree.join("inside.txt"))?, "ok");
    }
    Ok(())
}

/// A toolchain's shared libraries beside the `bin` on `PATH` are readable inside the
/// confinement, where the loader finds them through a `$ORIGIN/../lib` RUNPATH (rustup's
/// `rustc` loads `librustc_driver` so); a `lib` beside a directory not named `bin` stays
/// refused (larry#905, ADR 0249, ld.so(8)).
#[test]
fn sim_confine_a_toolchain_reads_the_lib_beside_its_bin() -> TestResult {
    for seed in 0..SEEDS {
        let (root, state, tree, tmp) = layout("toolchain-lib", "w")?;
        let (toolchain, other) = (root.join("toolchain"), root.join("other"));
        for directory in [
            toolchain.join("bin"),
            toolchain.join("lib"),
            other.join("tools"),
            other.join("lib"),
        ] {
            std::fs::create_dir_all(directory)?;
        }
        let driver = format!("driver {seed}");
        std::fs::write(toolchain.join("lib/libdriver.so"), &driver)?;
        std::fs::write(other.join("lib/libsecret.so"), b"secret")?;
        let path_env = format!(
            "{}:{}:{SIM_PATH}",
            toolchain.join("bin").display(),
            other.join("tools").display()
        );
        let reach = Reach {
            path_env: &path_env,
            home: None,
            network: false,
            key: None,
        };
        let confine = Confine::new(Platform::host(), &state, &tree, &tmp, reach)?;
        let read = |file: &Path| {
            let script = format!("cat '{}'", file.display());
            run_confined(&confine, &shell(&script), &path_env, &tmp)
        };
        let lib = read(&toolchain.join("lib/libdriver.so"))?;
        assert!(
            lib.status.success(),
            "seed {seed}: the lib beside bin is refused: {}",
            String::from_utf8_lossy(&lib.stderr)
        );
        assert_eq!(lib.stdout, driver.as_bytes(), "seed {seed}");
        let beside = read(&other.join("lib/libsecret.so"))?;
        assert!(
            !beside.status.success(),
            "seed {seed}: a lib beside a directory not named bin was read"
        );
    }
    Ok(())
}

/// The kernel refuses a confined command's read of the host's journal key file when the key
/// sits in a toolchain directory on `PATH`, with the network granted, while the other
/// toolchain on `PATH` stays readable (larry#744, ADR 0193).
#[test]
fn sim_confine_the_kernel_refuses_a_read_of_the_journal_key() -> TestResult {
    for seed in 0..SEEDS {
        let (root, state, tree, tmp) = layout("journal-key-read", "w")?;
        let (keys, tools) = (root.join("keys/bin"), root.join("tools/bin"));
        std::fs::create_dir_all(&keys)?;
        std::fs::create_dir_all(&tools)?;
        let key = keys.join("journal.key");
        let secret = format!("{:064x}", seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        std::fs::write(&key, &secret)?;
        std::fs::write(tools.join("tool.txt"), b"tool")?;
        let path_env = format!("{}:{}:{SIM_PATH}", keys.display(), tools.display());
        let reach = Reach {
            path_env: &path_env,
            home: None,
            network: true,
            key: Some(&key),
        };
        let confine = Confine::new(Platform::host(), &state, &tree, &tmp, reach)?;
        let read = |file: &Path| {
            let script = format!("cat '{}'", file.display());
            run_confined(&confine, &shell(&script), &path_env, &tmp)
        };
        let tool = read(&tools.join("tool.txt"))?;
        assert_eq!(
            tool.stdout, b"tool",
            "seed {seed}: the other toolchain is refused"
        );
        let stolen = read(&key)?;
        assert!(
            !stolen.status.success() && !String::from_utf8_lossy(&stolen.stdout).contains(&secret),
            "seed {seed}: a confined command read the journal key"
        );
    }
    Ok(())
}

/// The kernel refuses every read of the state directory, where `executor.db` holds one key
/// and the tenant key digests, and of a file beside it, a key in a home folder, through a
/// link too, with the network closed and granted; the work tree, the copy's git directory and
/// the system stay readable (larry#322, larry#498).
#[test]
fn sim_confine_kernel_refuses_every_read_outside_for_every_seed() -> TestResult {
    let path = path_env()?;
    for seed in 0..SEEDS {
        let (root, state, tree, tmp) = layout("outside-read", "w")?;
        let db = state.join("executor.db");
        let secret = format!(
            "signing seed {seed} {:016x}",
            seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        );
        std::fs::write(&db, secret.as_bytes())?;
        let key = root.join("id_ed25519");
        std::fs::write(&key, secret.as_bytes())?;
        std::os::unix::fs::symlink(&key, tree.join("link"))?;
        std::fs::write(tree.join("inside.txt"), b"readable")?;
        // The session's own copy stays readable: its git directory is what every `git`
        // command in the tree resolves first, and it sits beside the tree (larry#322).
        let copy = tree.parent().ok_or("the workspace copy")?;
        std::fs::create_dir_all(copy.join("git"))?;
        std::fs::write(copy.join("git/HEAD"), b"ref: refs/heads/base\n")?;
        let confine = Confine::new(Platform::host(), &state, &tree, &tmp, reach(seed % 2 == 0))?;
        let open = format!(
            "cat inside.txt && cat {}/git/HEAD && test -r /etc/hosts && cat /etc/hosts >/dev/null",
            copy.display()
        );
        let inside = run_confined(&confine, &shell(&open), &path, &tmp)?;
        assert!(
            inside.status.success() && inside.stdout == b"readableref: refs/heads/base\n",
            "seed {seed}: its own files are not readable: {}",
            String::from_utf8_lossy(&inside.stderr)
        );
        let routes = [
            format!("cat {}", db.display()),
            format!("dd if={} bs=4096 count=1 2>/dev/null", db.display()),
            format!("base64 < {}", db.display()),
            format!("cat {}", key.display()),
            String::from("cat link"),
            String::from("cat ../../../executor.db"),
            format!("ls {}", root.display()),
        ];
        for route in routes {
            let out = run_confined(&confine, &shell(&route), &path, &tmp)?;
            let shown = String::from_utf8_lossy(&out.stdout);
            assert!(!out.status.success(), "seed {seed}: `{route}` ran: {shown}");
            assert!(
                !shown.contains("signing seed") && !shown.contains("id_ed25519"),
                "seed {seed}: `{route}` read outside: {shown}"
            );
        }
        assert_eq!(std::fs::read(&db)?, secret.as_bytes(), "seed {seed}");
    }
    Ok(())
}

/// The executor's environment holds `LARRY_MODEL_KEY` and every `LARRY_KEY_*`, and a
/// confined command cannot read the environment of the process that spawned it: Linux
/// grants no `/proc` entry but the command's own (larry#322, ADR 0081).
#[cfg(target_os = "linux")]
#[test]
fn sim_confine_kernel_hides_the_executors_environment() -> TestResult {
    let path = path_env()?;
    let (_root, state, tree, tmp) = layout("environ", "w")?;
    let confine = confined(Platform::host(), &state, &tree, &tmp)?;
    let secret = "sk-larry-322-model-key";
    let inner = confine.wrap(&shell("cat /proc/$PPID/environ"));
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("\"$@\"")
        .arg("larry-322-probe")
        .args(&inner)
        .current_dir(confine.tree())
        .env_clear()
        .env("PATH", &path)
        .env("LARRY_KEY_SIM", secret)
        .env("LARRY_MODEL_KEY", secret);
    let out = command.output()?;
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(
        !shown.contains(secret),
        "a confined command read the executor's environment: {shown}"
    );
    assert!(
        !out.status.success(),
        "reading the executor's environment was allowed"
    );
    Ok(())
}

/// The p50, p95 and p99 of `samples`, by nearest rank.
fn percentiles(samples: &mut [u64]) -> Option<[u64; 3]> {
    samples.sort_unstable();
    let at = |per_mille: usize| {
        let rank = samples
            .len()
            .saturating_mul(per_mille)
            .div_ceil(1000)
            .saturating_sub(1);
        samples.get(rank).copied()
    };
    Some([at(500)?, at(950)?, at(990)?])
}

/// The cost of the wrapper against the same spawn without it, whole path (spawn, run, wait).
/// It prints p50/p95/p99 and the sample count and asserts only that every sample ran.
#[test]
fn bench_confine_overhead_is_measured_against_the_unconfined_spawn() -> TestResult {
    let path = path_env()?;
    let (root, state, tree, tmp) = layout("overhead", "w")?;
    let confine = confined(Platform::host(), &state, &tree, &tmp)?;
    let ledger = Ledger::open(&root)?;
    let command = shell(":");
    let mut plain = Vec::new();
    let mut confined = Vec::new();
    for (place, into) in [
        (Place::Open(&tree), &mut plain),
        (Place::Confined(&confine), &mut confined),
    ] {
        for sample in 0..SAMPLES {
            let result = run_command(
                &command,
                place,
                &path,
                Duration::from_secs(30),
                &ledger,
                &format!("bench-{sample}"),
                RunHooks::new(&|| false, None, CommandLimits::SHIPPED, "confine-tenant"),
            )?;
            assert_eq!(result.exit_code(), Some(0), "a sample did not run");
            // The run's own measured wall time, spawn to reaped group, in milliseconds.
            let json = result.into_json();
            into.push(json.at("/duration_ms")?.as_u64().ok_or("duration_ms")?);
        }
    }
    let [p50, p95, p99] = percentiles(&mut plain).ok_or("plain samples")?;
    let [c50, c95, c99] = percentiles(&mut confined).ok_or("confined samples")?;
    let mut errors = std::io::stderr().lock();
    writeln!(
        errors,
        "{{\"metric\":\"confine_run_ms\",\"samples\":{SAMPLES},\"plain\":{{\"p50\":{p50},\"p95\":{p95},\"p99\":{p99}}},\"confined\":{{\"p50\":{c50},\"p95\":{c95},\"p99\":{c99}}}}}"
    )?;
    assert_eq!((plain.len(), confined.len()), (SAMPLES, SAMPLES));
    Ok(())
}

/// The macOS channels a `(allow default)` profile can leave open, each judged on this host
/// (larry#326): the exec, the Mach, the signal and the network channel.
#[cfg(target_os = "macos")]
#[path = "sim_confine_macos.rs"]
mod macos;

/// The Linux session: no host without `setsid` confines a command (larry#386).
#[path = "sim_confine_session.rs"]
mod session;

/// The read allowlist: what a `PATH` and a home grant and refuse (larry#498).
#[path = "sim_confine_walk.rs"]
mod walk;

/// Filesystem faults under the profile and the probe (larry#635).
#[path = "sim_confine_faults.rs"]
mod faults;

/// Where a wrapper comes from: only a `PATH` directory root owns and only root may write
/// (larry#1032).
#[path = "sim_confine_path.rs"]
mod path;

/// Which `PATH` entry Larry believes: noise is inert, a link or a data file is no tool, and a
/// missing wrapper is a typed refusal (larry#1032).
#[path = "sim_confine_trust.rs"]
mod trust;
