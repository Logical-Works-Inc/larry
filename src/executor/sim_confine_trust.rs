//! Which `PATH` entry Larry will believe when it looks for a wrapper (larry#1032, CWE-427 and
//! CWE-367): noise in `PATH` is inert, a data file is no tool, a link in a directory the model
//! could write is no root-owned entry, and a wrapper the host lacks is a typed refusal that runs
//! nothing. The seeded family builds hostile `PATH`s from pieces and judges each against the one
//! clean answer, never against the code's own rules; the cases around it name one human story
//! each.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use lgwks_std::seeded::Seeded;

use super::{
    Confine, ConfineError, Platform, SANDBOX_EXEC, SETPRIV, SETSID, SIM_PATH, TestResult,
    installed_on, layout, reach, supported_with,
};
use crate::executor::sim_tree::scratch;

/// Every tool Larry resolves: the three wrappers, the probe's shell and the gate's two shells.
const TOOLS: [&str; 5] = [SETSID, SETPRIV, SANDBOX_EXEC, "sh", "dash"];

/// Seeds the hostile-`PATH` family draws from.
const SEEDS: u64 = 24;

/// A script that does what a planted wrapper would: nothing the model should have been able to
/// cause.
const PLANT: &[u8] = b"#!/bin/sh\nexit 0\n";

/// A directory of `mode` holding every tool as a user-owned executable.
fn planted(dir: &Path, mode: u32) -> TestResult {
    std::fs::create_dir_all(dir)?;
    for tool in TOOLS {
        let file = dir.join(tool);
        std::fs::write(&file, PLANT)?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// `entries` as one `PATH` value.
fn joined(entries: &[OsString]) -> Result<OsString, std::env::JoinPathsError> {
    std::env::join_paths(entries)
}

/// The answer on the one clean `PATH` every hostile one must match.
fn clean(tool: &str) -> Option<String> {
    installed_on(tool, OsStr::new(SIM_PATH))
}

/// No tool is run by a name that passes through `root`, a directory the model could write: the
/// model could swap any part of that name between the check and the launch (CWE-367).
fn never_through(root: &Path, way: &OsStr) {
    let control = TOOLS.iter().filter(|tool| clean(tool).is_some()).count();
    assert!(control > 0, "the system holds at least one tool to find");
    for tool in TOOLS {
        let found = installed_on(tool, way);
        assert!(
            found
                .as_deref()
                .is_none_or(|path| !Path::new(path).starts_with(root)),
            "{tool} is run by {found:?}, a name that passes through {}, which the model can change",
            root.display()
        );
    }
}

/// A person who links `/usr/bin` into a directory the model could write hands Larry a name whose
/// meaning the model can change between the check and the launch: the path Larry runs by must not
/// pass through the link. Bug caught: `metadata` follows links, so the owner it reads is the
/// target's and the user-owned link in the path is never judged (CWE-367).
#[test]
fn a_link_through_a_user_directory_is_no_root_owned_entry() -> TestResult {
    let root = scratch("trust-link")?;
    std::os::unix::fs::symlink("/usr/bin", root.join("bin"))?;
    never_through(&root, root.join("bin").as_os_str());
    Ok(())
}

/// A person who spells a way into `/usr/bin` with `..` through a directory the model could swap
/// for a link has a name whose `..` the model decides. Bug caught: the check reads the owner of
/// where the name lands, never the directories it passes through (CWE-367).
#[test]
fn a_dotdot_through_a_user_directory_is_no_root_owned_entry() -> TestResult {
    let root = scratch("trust-dotdot")?;
    std::fs::create_dir(root.join("x"))?;
    let way = root.join("x/../../../../../../usr/bin");
    never_through(&root, way.as_os_str());
    Ok(())
}

/// A `PATH` entry spelled relative to the directory Larry stands in, however many `..` it climbs
/// to land on the system's own `/usr/bin`, is no entry: where it lands is the working
/// directory's say, and the working directory is the model's. Bug caught: an owner check alone
/// believes a relative name whose target is root-owned (CWE-427).
#[test]
fn a_relative_entry_that_climbs_to_a_system_directory_is_no_entry() {
    let control = TOOLS.iter().filter(|tool| clean(tool).is_some()).count();
    assert!(control > 0, "the system holds at least one tool to find");
    let climb = "../".repeat(64);
    for way in [
        format!("{climb}usr/bin"),
        format!("{climb}bin"),
        format!("{climb}usr/bin/"),
    ] {
        for tool in TOOLS {
            assert_eq!(
                installed_on(tool, OsStr::new(&way)),
                None,
                "{tool} is found through the relative entry {way}, whose meaning the working directory decides"
            );
        }
    }
}

/// A directory is not a tool however it is named: `/usr` holds `bin`, `lib` and `local`, all
/// root-owned, and a launcher that takes the first name it finds hands the kernel a directory to
/// execute. Bug caught: an owner check without a file check answers `Some("/usr/bin")` for `bin`.
#[test]
fn a_root_owned_directory_named_like_a_tool_is_no_tool() {
    for name in ["bin", "lib", "local", "share"] {
        let there = Path::new("/usr").join(name);
        if there.is_dir() {
            assert_eq!(
                installed_on(name, OsStr::new("/usr")),
                None,
                "{name} is a directory of the system, not something to run"
            );
        }
    }
    assert!(
        Path::new("/usr/bin").is_dir(),
        "the control: the system keeps /usr/bin"
    );
}

/// Entries that make the filesystem itself answer with an error, not with a missing name: a link
/// that points at itself, a link to nothing, a file where a directory goes, a name of 300 letters,
/// a directory nobody may enter, a tree of links that loops two deep. None of them moves an
/// answer or panics, before the system's directories or after them, and sixty-four threads
/// resolving at once (an agent running copies of itself) all get the one answer.
#[test]
fn entries_the_filesystem_refuses_to_open_never_move_an_answer() -> TestResult {
    let root = scratch("trust-errno")?;
    let own = |name: &str| root.join(name);
    std::os::unix::fs::symlink(own("self"), own("self"))?;
    std::os::unix::fs::symlink(own("gone"), own("dangling"))?;
    std::os::unix::fs::symlink(own("b"), own("a"))?;
    std::os::unix::fs::symlink(own("a"), own("b"))?;
    std::fs::write(own("plain"), PLANT)?;
    planted(&own("shut"), 0o000)?;
    let long = own(&"n".repeat(300));
    let noise: Vec<OsString> = [
        own("self"),
        own("dangling"),
        own("a"),
        own("plain"),
        own("shut"),
        long,
        own("self").join("x"),
        own("plain").join("sh"),
    ]
    .iter()
    .map(|path| path.clone().into_os_string())
    .collect();
    let system: Vec<OsString> = SIM_PATH.split(':').map(OsString::from).collect();
    let after = joined(&[noise.clone(), system.clone()].concat())?;
    let before = joined(&[system, noise].concat())?;
    let verdicts: Vec<(String, Option<String>)> = TOOLS
        .iter()
        .map(|tool| ((*tool).to_owned(), clean(tool)))
        .collect();
    assert!(
        verdicts.iter().any(|one| one.1.is_some()),
        "the system holds a tool to find"
    );
    std::thread::scope(|scope| {
        for _copy in 0..64 {
            scope.spawn(|| {
                for verdict in &verdicts {
                    assert_eq!(installed_on(&verdict.0, &after), verdict.1, "{}", verdict.0);
                    assert_eq!(
                        installed_on(&verdict.0, &before),
                        verdict.1,
                        "{}",
                        verdict.0
                    );
                }
            });
        }
    });
    std::fs::set_permissions(own("shut"), std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// A root-owned data file in a root-owned directory ahead of the real tool is not the tool: a
/// launcher skips what it cannot execute and goes on, and so must this. Bug caught: `is_file` and
/// an owner check say nothing about the execute bit, so `/etc/passwd` answers for `passwd`, the
/// launch fails with permission denied and the real one behind it is never reached.
#[test]
fn a_root_owned_data_file_never_shadows_the_tool_behind_it() -> TestResult {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata("/etc/passwd")?;
    assert!(
        meta.uid() == 0 && meta.mode() & 0o111 == 0,
        "the fixture is a root-owned file that nothing may execute"
    );
    assert_eq!(
        installed_on("passwd", OsStr::new("/etc")),
        None,
        "a file nothing may execute is not installed"
    );
    assert_eq!(
        installed_on("passwd", OsStr::new("/etc:/usr/bin")),
        installed_on("passwd", OsStr::new("/usr/bin")),
        "the directory of data ahead of the tool changes nothing"
    );
    Ok(())
}

/// Noise in `PATH`, whatever its size, order or spelling, changes no answer: relative and empty
/// entries, planted directories of every mode, files, missing directories, names that are not
/// UTF-8 and the world-writable system directories, ahead of the system's own or after it. Every
/// tool resolves to exactly what the clean `PATH` gives, and noise alone resolves nothing. The
/// oracle is the clean answer, not the code's own rules; 4 to 8,192 entries a seed.
#[test]
fn sim_noise_in_path_is_inert() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(0x1032_0000 ^ seed);
        let root = scratch(&format!("trust-noise-{seed}"))?;
        let open = root.join("open");
        let shut = root.join("shut");
        planted(&open, 0o777)?;
        planted(&shut, 0o755)?;
        let file = shut.join("sh");
        let count = 4_usize.wrapping_shl(u32::try_from(seed % 12)?);
        let mut noise: Vec<OsString> = Vec::with_capacity(count);
        for index in 0..count {
            let entry = match rng.below(14)? {
                0 => OsString::new(),
                1 => OsString::from("."),
                2 => OsString::from("bin"),
                3 => OsString::from("../open"),
                4 => OsString::from("~/bin"),
                5 => OsString::from("$HOME/bin"),
                6 => open.clone().into_os_string(),
                7 => shut.clone().into_os_string(),
                8 => OsString::from(format!("/no-such-directory-{seed}-{index}")),
                9 => file.clone().into_os_string(),
                10 => OsString::from_vec(vec![b'/', 0xff, b'x']),
                11 => OsString::from("/tmp"),
                12 => OsString::from("/var/tmp"),
                _ => root.join("open/../shut").into_os_string(),
            };
            noise.push(entry);
        }
        let only = joined(&noise)?;
        let system: Vec<OsString> = vec![OsString::from("/usr/bin"), OsString::from("/bin")];
        let before = joined(&[noise.as_slice(), system.as_slice()].concat())?;
        let after = joined(&[system.as_slice(), noise.as_slice()].concat())?;
        for tool in TOOLS {
            assert_eq!(
                installed_on(tool, &before),
                clean(tool),
                "seed {seed}: {count} noise entries ahead changed {tool}"
            );
            assert_eq!(
                installed_on(tool, &after),
                clean(tool),
                "seed {seed}: {count} noise entries behind changed {tool}"
            );
            assert_eq!(
                installed_on(tool, &only),
                None,
                "seed {seed}: noise alone supplied {tool}"
            );
        }
        for platform in [Platform::Macos, Platform::Linux] {
            let refused = supported_with(platform, &|tool| installed_on(tool, &only).is_some());
            let first = platform.wrappers().and_then(|tools| tools.first().copied());
            assert!(
                matches!(refused, Err(ConfineError::MissingWrapper { tool }) if Some(tool) == first),
                "seed {seed}: {platform:?} with no system directory is {refused:?}, not a typed refusal naming {first:?}"
            );
        }
    }
    Ok(())
}

/// A person on the other platform's wrapper (a Linux argv built on a Mac, a Seatbelt one on a
/// box) gets the first missing wrapper by name, runs nothing, and the probe leaves no file
/// behind. Bug caught: a wrapper word left as a bare name would be looked up by the command's
/// own `PATH`, which can answer from the model's tree.
#[test]
fn a_wrapper_the_host_lacks_is_a_typed_refusal_that_writes_nothing() -> TestResult {
    let foreign = if Platform::host() == Platform::Macos {
        Platform::Linux
    } else {
        Platform::Macos
    };
    let (_root, state, tree, tmp) = layout("trust-foreign", "w")?;
    let confine = Confine::new(foreign, &state, &tree, &tmp, reach(false))?;
    let first = foreign
        .wrappers()
        .and_then(|tools| tools.first().copied())
        .ok_or("the foreign platform has wrappers")?;
    let command = [String::from("true")];
    assert!(
        matches!(confine.launch(&command), Err(ConfineError::MissingWrapper { tool }) if tool == first),
        "a wrapper the host lacks is named"
    );
    let probed = confine.probe(SIM_PATH);
    assert!(
        matches!(probed, Err(ConfineError::MissingWrapper { tool }) if tool == first),
        "the probe names it too: {probed:?}"
    );
    let left: Vec<_> = std::fs::read_dir(&tmp)?.collect::<Result<_, _>>()?;
    let beside = tmp
        .parent()
        .ok_or("the workspace copy")?
        .join("probe-outside");
    assert!(
        left.is_empty() && !beside.exists(),
        "a refused probe leaves nothing: {left:?}"
    );
    Ok(())
}

/// The host's own wrapper words are replaced by the files that are installed and nothing else is:
/// a command whose own words spell every wrapper, a profile, a rule list and a `--` pass through
/// verbatim, behind exactly as many words as the wrapper has. Bug caught: replacing by value
/// instead of by position would rewrite the model's own `setsid` and `sh`.
#[test]
fn launch_rewrites_the_wrapper_words_and_never_the_commands() -> TestResult {
    let host = Platform::host();
    super::supported(host)?;
    let (_root, state, tree, tmp) = layout("trust-launch", "w")?;
    let confine = Confine::new(host, &state, &tree, &tmp, reach(false))?;
    let command: Vec<String> = [
        SETSID,
        SETPRIV,
        SANDBOX_EXEC,
        "sh",
        "dash",
        "-p",
        "--landlock-rule",
        "--",
        "",
        "é→ ; $(true) `x`",
    ]
    .map(String::from)
    .to_vec();
    let wrapped = confine.wrap(&command);
    let launched = confine.launch(&command)?;
    assert_eq!(launched.len(), wrapped.len(), "no word is added or lost");
    let tools = host.wrappers().ok_or("the host has wrappers")?;
    let start = wrapped.len().saturating_sub(command.len());
    assert_eq!(
        launched.get(start..),
        Some(command.as_slice()),
        "the command's words pass through untouched"
    );
    for (index, word) in launched.iter().take(start).enumerate() {
        match tools.get(index) {
            Some(tool) => {
                let path = Path::new(word);
                assert!(
                    path.is_absolute()
                        && path.file_name() == Some(OsStr::new(tool))
                        && path.is_file(),
                    "word {index} is the installed {tool}: {word}"
                );
            }
            None => assert_eq!(
                Some(word),
                wrapped.get(index),
                "word {index} is the wrapper's own"
            ),
        }
    }
    assert_eq!(
        launched,
        confine.launch(&command)?,
        "the same host answers the same"
    );
    Ok(())
}
