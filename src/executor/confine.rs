//! Kernel confinement of one command (larry#243, ADR 0046; larry#498): a command
//! reads its workspace, the toolchains on `PATH` and the system, writes only its tree and
//! scratch directory, and reaches the network only when its task holds a grant. Every other
//! read and write is refused by the kernel, whatever the model chose or the repository holds.
//!
//! The mechanism is the platform's own wrapper in front of the command's argv:
//! `/usr/bin/sandbox-exec -p <profile>` on macOS (file contents denied except the read
//! directories and the workspace; the state directory denied but the session's own copy; writes
//! denied except the tree, its scratch directory and one shell device; the network denied
//! without a grant, and local sockets with one but the host resolver's; launch services,
//! signals outside the command's process group and the `open`, `launchctl` and `osascript`
//! launchers denied, larry#326), and `/usr/bin/setsid` then `/usr/bin/setpriv` with a Landlock
//! allowlist and a seccomp filter on Linux (own session with no controlling terminal,
//! larry#386; reads beneath the allowlist; read and write beneath the tree and scratch
//! directory; the `netfilter` filter). Every descendant inherits it. Source: Apple's Seatbelt
//! profile language, the Linux Landlock documentation, seccomp(2), and `lgwks_bot::rt::process`,
//! whose `SandboxProfile::validate` and `LandlockRules::validate` refuse what could not confine
//! anything before a spawn. The estate has no public std-spawn wrapper, deny-default read
//! profile or network rule (logicalworks-crates#1075), so the argv spellings are Larry's.
//! `sandbox-exec` is deprecated by Apple; Nova is its replacement (logicalworks-crates#846).
//!
//! The state directory is not a read root (larry#322, ADR 0081): `executor.db` holds the
//! receipt signing seed. The one path beneath it a command reads is the session's own copy
//! (`<state>/ws/<task>`). The executor holds `LARRY_MODEL_KEY` and every `LARRY_KEY_*`, so
//! Linux reads no `/proc` entry but the command's own and the host's tunables, and macOS
//! denies the kernel interface returning a process's arguments and environment.
//!
//! A platform with no wrapper, a missing wrapper, a processor with no filter and a wrapper that
//! does not confine on this host each refuse with a typed [`ConfineError`]; nothing runs bare.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lgwks_bot::rt::process::{LandlockRules, PathAccess, SandboxProfile};
use lgwks_macros::Error;

use super::ExecError;
use super::run::clip;

/// The seccomp filter that closes the network on Linux.
#[path = "netfilter.rs"]
mod netfilter;

/// The macOS wrapper: it confines itself, then execs the command.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The util-linux wrapper that applies Landlock rules and the seccomp filter, then execs the
/// command.
const SETPRIV: &str = "/usr/bin/setpriv";

/// The util-linux tool that starts the command in a session of its own, so it has no
/// controlling terminal and `/dev/tty` opens nothing (larry#386, ADR 0091). The executor
/// launches through it whenever it is the wrapper's first word, and never adds a second one.
pub(super) const SETSID: &str = "/usr/bin/setsid";

/// The tools a Linux confinement runs, in launch order: no host confines a command without
/// both, because `setpriv` alone leaves the person's terminal open (larry#386).
const LINUX_TOOLS: [&str; 2] = [SETSID, SETPRIV];

/// The system directories a command reads on Linux: programs, libraries and configuration.
const LINUX_SYSTEM: [&str; 8] = [
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/etc", "/opt",
];

/// Where a granted command's resolver configuration lives when `/etc/resolv.conf` links to it.
const LINUX_RESOLVER: &str = "/run/systemd/resolve";

/// The system directories a command reads on macOS: programs, frameworks, the developer tools
/// and configuration. The last four are links, so the profile names what they resolve to.
const MACOS_SYSTEM: [&str; 12] = [
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/Applications",
    "/opt",
    "/etc",
    "/var/select",
    "/var/db/dyld",
    "/var/db/timezone",
    "/var/db/xcode_select_link",
];

/// The one device a command writes: the person's terminal is not one (larry#323).
const DEVICE_WRITE: &str = "/dev/null";

/// The devices a command only reads.
const DEVICE_READS: [&str; 3] = ["/dev/zero", "/dev/random", "/dev/urandom"];

/// The `/proc` entries a command reads instead of all of `/proc`, whose
/// `/proc/<pid>/environ` holds the executor's own environment and its model keys
/// (larry#322). `/proc/self` keeps its spelling: it names the wrapper's own process, which is
/// the command's once it execs.
const PROC_READS: [&str; 2] = ["/proc/self", "/proc/sys"];

/// The rules `LandlockRules` carries beside the read roots: the session's copy, the tree, the
/// scratch directory and the two `/proc` entries.
const FIXED_RULES: usize = 5;

/// The most read roots the allowlist carries: the estate's bound less the fixed rules. Larry
/// keeps no bound of its own (larry#382).
const MAX_READ_ROOTS: usize = LandlockRules::MAX_RULES.saturating_sub(FIXED_RULES);

/// `setpriv`'s access list for read and execute beneath a directory.
const READ_LIST: &str = "execute,read-file,read-dir";

/// `setpriv`'s access list for read, execute, create, change and remove.
const WRITE_LIST: &str = "execute,write-file,read-file,read-dir,remove-dir,remove-file,\
make-char,make-dir,make-reg,make-sock,make-fifo,make-block,make-sym,refer,truncate";

/// What the written device is given (Landlock refuses a directory right on a file).
const DEVICE_LIST: &str = "write-file,read-file,truncate";

/// What a read device is given.
const DEVICE_READ_LIST: &str = "read-file";

/// The file the Linux filter is written to, beside the tree: a command reads its workspace and
/// never writes it.
const FILTER_FILE: &str = "net.seccomp";

/// Bytes of a refused probe's stderr kept for its message.
const PROBE_STDERR: usize = 256;

/// The probe: write the allowed path (`$1`), then the forbidden one (`$2`). Exit 2
/// when the allowed write fails, 3 when the forbidden one lands, 0 when the
/// confinement lets exactly the first through.
const PROBE_SCRIPT: &str = "printf '' > \"$1\" || exit 2; printf '' > \"$2\" && exit 3; exit 0";

/// Where a command runs, as the confinement knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Platform {
    /// macOS: Seatbelt through `sandbox-exec`.
    Macos,
    /// Linux: Landlock and seccomp through `setpriv`.
    Linux,
    /// Any other target: there is no wrapper, so no command runs.
    Other,
}

impl Platform {
    /// The platform this binary was built for.
    pub(crate) const fn host() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }

    /// The platform's name in a refusal.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::Other => "this platform",
        }
    }

    /// The platform's wrapper programs, every one needed, or `None` when it has none.
    const fn wrappers(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Macos => Some(&[SANDBOX_EXEC]),
            Self::Linux => Some(&LINUX_TOOLS),
            Self::Other => None,
        }
    }
}

/// Whether the operator opted out of confinement: `LARRY_EXEC_OPEN` is unset, or exactly `1`.
/// Any other value is refused by name, so a typo never decides where a command runs.
pub(super) fn opted_out(read: &dyn Fn(&str) -> Option<String>) -> Result<bool, ExecError> {
    match read("LARRY_EXEC_OPEN") {
        None => Ok(false),
        Some(value) if value == "1" => Ok(true),
        Some(value) => Err(ExecError::BadOpen { value }),
    }
}

/// What one confinement's commands may reach beyond their own workspace (larry#498).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reach<'a> {
    /// The `PATH` commands are found on: its directories are the toolchains they read.
    pub(crate) path_env: &'a str,
    /// The person's home: no read root is it or holds it.
    pub(crate) home: Option<&'a str>,
    /// Whether the task holds a network grant.
    pub(crate) network: bool,
    /// The host's journal key file: no read root is it or holds it (larry#744).
    pub(crate) key: Option<&'a Path>,
}

/// Why a command could not be confined; nothing runs.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfineError {
    /// The platform has no wrapper (Windows, the BSDs), or the processor no filter.
    #[error(
        "{platform} has no kernel confinement for commands, so Larry runs none (macOS and Linux have one)"
    )]
    Unsupported {
        /// The platform's name.
        platform: &'static str,
    },
    /// The platform's wrapper program is not installed.
    #[error("the confinement tool {tool} is not installed")]
    MissingWrapper {
        /// The wrapper's path.
        tool: &'static str,
    },
    /// A path the confinement names could not be resolved or written.
    #[error("the workspace path {} cannot be confined: {source}", path.display())]
    Path {
        /// The path.
        path: PathBuf,
        /// Why it could not be resolved.
        source: io::Error,
    },
    /// The workspace copy is not a directory beneath the state directory, so a read
    /// exception for it would open the state directory and the key store in it.
    #[error(
        "the workspace copy {} is not beneath the state directory {}, so confining the state would open it",
        workspace.display(),
        state.display()
    )]
    NotBeneath {
        /// The workspace copy.
        workspace: PathBuf,
        /// The state directory.
        state: PathBuf,
    },
    /// The scratch is not the workspace copy's own `tmp`: the state, a hidden path or the copy
    /// would let a command write what the confinement hides (larry#557).
    #[error("the scratch directory {} is not the workspace copy's own tmp beneath {}, so a command could write the state", scratch.display(), workspace.display())]
    Scratch {
        /// The scratch directory as resolved.
        scratch: PathBuf,
        /// The workspace copy it must sit directly beneath.
        workspace: PathBuf,
    },
    /// The estate refused the profile or the rules: not UTF-8, a control byte, over a bound.
    #[error("the confinement was refused: {0}")]
    Invalid(#[source] io::Error),
    /// `PATH` names more directories than the allowlist holds.
    #[error(
        "PATH and the system need {roots} read rules, more than the {bound} the confinement holds; shorten PATH"
    )]
    TooManyRoots {
        /// The roots needed.
        roots: usize,
        /// The most the allowlist holds.
        bound: usize,
    },
    /// The state directory lies in a system directory every command reads.
    #[error(
        "the state directory {} is inside {}, which every command reads; put it elsewhere",
        state.display(),
        root.display()
    )]
    StateExposed {
        /// The system directory.
        root: PathBuf,
        /// The state directory.
        state: PathBuf,
    },
    /// The host's journal key file lies in a system directory every command reads, so any
    /// approved command could read it (larry#744).
    #[error(
        "the journal key {} is inside {}, which every command reads; name a file elsewhere with LARRY_JOURNAL_KEY_FILE",
        key.display(),
        root.display()
    )]
    KeyExposed {
        /// The system directory.
        root: PathBuf,
        /// The key file.
        key: PathBuf,
    },
    /// The wrapper ran and did not confine, or did not run at all.
    #[error("the confinement does not hold on this host: {detail}")]
    Probe {
        /// What the probe saw.
        detail: String,
    },
}

/// Whether `platform` can confine a command, `present` saying whether a tool is installed: the
/// first wrapper program missing is the refusal.
fn supported_with(platform: Platform, present: &dyn Fn(&str) -> bool) -> Result<(), ConfineError> {
    let Some(tools) = platform.wrappers() else {
        return Err(ConfineError::Unsupported {
            platform: platform.name(),
        });
    };
    match tools.iter().copied().find(|tool| !present(tool)) {
        Some(tool) => Err(ConfineError::MissingWrapper { tool }),
        None => Ok(()),
    }
}

/// Whether `platform` can confine a command on this host: it has a wrapper and every program of it is installed.
pub(crate) fn supported(platform: Platform) -> Result<(), ConfineError> {
    supported_with(platform, &|tool| Path::new(tool).is_file())
}

/// `path` as the UTF-8 text a profile and a rule carry.
fn text(path: &Path) -> Result<&str, ConfineError> {
    path.to_str().ok_or_else(|| {
        ConfineError::Invalid(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a confined path is UTF-8 text",
        ))
    })
}

/// `path` resolved the way the kernel resolves it, which is the path a profile must name.
fn resolved(path: &Path) -> Result<PathBuf, ConfineError> {
    std::fs::canonicalize(path).map_err(|source| ConfineError::Path {
        path: path.to_path_buf(),
        source,
    })
}

/// The directories beyond the workspace a command reads, resolved, sorted and with none beneath
/// another: each of `system` that exists, which must hold neither the state directory nor the
/// journal key, and each `PATH` directory that neither touches the state directory nor is or
/// holds the person's home or the journal key (larry#744). A `PATH` entry that is relative or
/// names no directory grants nothing. A `PATH` directory named `bin` also grants the `lib`
/// beside it, under the same guards: the loader finds a toolchain's libraries there through a
/// `$ORIGIN/../lib` RUNPATH, as rustup's `rustc` does (larry#905, ADR 0249).
fn read_roots(
    system: &[&str],
    state: &Path,
    reach: Reach<'_>,
) -> Result<Vec<PathBuf>, ConfineError> {
    let touches = |root: &Path| state.starts_with(root) || root.starts_with(state);
    // The key as named and as the kernel resolves it: a root holding either spelling reads it.
    let mut keys = Vec::new();
    if let Some(key) = reach.key {
        keys.push(key.to_path_buf());
        if let Ok(real) = std::fs::canonicalize(key) {
            keys.push(real);
        }
    }
    let holds_key = |root: &Path| keys.iter().any(|key| key.starts_with(root));
    let mut roots = Vec::new();
    for named in system.iter().map(Path::new).filter(|path| path.is_dir()) {
        let root = resolved(named)?;
        if touches(&root) {
            return Err(ConfineError::StateExposed {
                root,
                state: state.to_path_buf(),
            });
        }
        if let Some(key) = keys.iter().find(|key| key.starts_with(&root)) {
            return Err(ConfineError::KeyExposed {
                key: key.clone(),
                root,
            });
        }
        roots.push(root);
    }
    let mut homes = Vec::new();
    if let Some(home) = reach.home {
        homes.push(PathBuf::from(home));
        if let Ok(real) = std::fs::canonicalize(home) {
            homes.push(real);
        }
    }
    let grants = |root: &Path| {
        let holds_home = root.parent().is_none() || homes.iter().any(|home| home.starts_with(root));
        root.is_dir() && !holds_home && !touches(root) && !holds_key(root)
    };
    for entry in std::env::split_paths(reach.path_env).filter(|entry| entry.is_absolute()) {
        let Ok(root) = std::fs::canonicalize(&entry) else {
            continue;
        };
        if !grants(&root) {
            continue;
        }
        let sibling = sibling_lib(&root).filter(|lib| grants(lib));
        roots.push(root);
        roots.extend(sibling);
    }
    roots.sort();
    let mut kept: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !kept.iter().any(|granted| root.starts_with(granted)) {
            kept.push(root);
        }
    }
    bounded(kept, MAX_READ_ROOTS)
}

/// The `lib` beside `root`, resolved, when `root` is a directory named `bin` and that `lib`
/// resolves; a missing one grants nothing.
fn sibling_lib(root: &Path) -> Option<PathBuf> {
    if root.file_name() != Some(OsStr::new("bin")) {
        return None;
    }
    let Ok(lib) = std::fs::canonicalize(root.parent()?.join("lib")) else {
        return None;
    };
    Some(lib)
}

/// `roots`, refused when there are more than `bound`.
fn bounded(roots: Vec<PathBuf>, bound: usize) -> Result<Vec<PathBuf>, ConfineError> {
    if roots.len() > bound {
        return Err(ConfineError::TooManyRoots {
            roots: roots.len(),
            bound,
        });
    }
    Ok(roots)
}

/// `value` as one SBPL string literal's content.
fn quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(character),
        }
    }
    out
}

/// ` (<filter> "<path>")` for each of `paths`.
fn filters(source: &mut String, filter: &str, paths: &[&str]) {
    for path in paths {
        source.push_str(" (");
        source.push_str(filter);
        source.push_str(" \"");
        source.push_str(&quoted(path));
        source.push_str("\")");
    }
}

/// The macOS argv prefix: deny every read beneath `state` but the session's own copy
/// (`workspace`, which holds the tree and the scratch directory), the contents of every file
/// outside `reads` and that copy, every write but beneath the tree and scratch directory and
/// to the one device, and the network unless the task holds a grant.
fn seatbelt(
    state: &str,
    workspace: &str,
    tree: &str,
    scratch: &str,
    reads: &[PathBuf],
    network: bool,
) -> Result<Vec<String>, ConfineError> {
    let mut read_texts = Vec::with_capacity(reads.len());
    for root in reads {
        read_texts.push(text(root)?);
    }
    let own = [workspace, tree, scratch];
    let mut source = String::from("(version 1)(allow default)(deny file-read* (require-all");
    filters(&mut source, "subpath", &[state]);
    source.push_str(" (require-not (require-any");
    filters(&mut source, "subpath", &own);
    source.push_str("))))");
    // Contents only: a name is still resolved and statted, and nothing outside is read.
    source.push_str("(deny file-read-data file-read-xattr (require-not (require-any");
    filters(&mut source, "literal", &["/", DEVICE_WRITE]);
    filters(&mut source, "literal", &DEVICE_READS);
    filters(&mut source, "literal", &["/dev/dtracehelper"]);
    filters(&mut source, "subpath", &["/dev/fd"]);
    filters(&mut source, "subpath", &read_texts);
    filters(&mut source, "subpath", &own);
    source.push_str(")))");
    source.push_str("(deny file-write* (require-not (require-any");
    filters(&mut source, "subpath", &[tree, scratch]);
    filters(&mut source, "literal", &[DEVICE_WRITE]);
    source.push_str(")))");
    // The person's controlling terminal is no route to a command's paint or its keys
    // (larry#323): Linux gives the command a session of its own, and here the profile refuses
    // the device for reading, the write deny above having already left it out.
    source.push_str("(deny file-read* (literal \"/dev/tty\"))");
    // The one kernel interface that returns another process's arguments and
    // environment (`KERN_PROCARGS2`), which `ps e` reads: the executor's holds its
    // model keys (larry#322).
    source.push_str("(deny sysctl-read (sysctl-name \"kern.procargs2\"))");
    // A launch service asks another process to act with the person's authority, and a name
    // lookup is one too, so every one is denied (larry#326).
    source.push_str("(deny mach-lookup)");
    // SBPL gives the last matching rule the decision, so each allow follows its deny.
    if network {
        // A name lookup is a client of the host resolver, so a grant keeps its services and
        // its socket. Every other local socket runs work outside the profile.
        source.push_str(
            "(allow mach-lookup (global-name \"com.apple.mDNSResponder\") \
             (global-name \"com.apple.dnssd.service\"))",
        );
        source.push_str("(deny network-outbound (remote unix-socket))");
        source.push_str(
            "(allow network-outbound (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))",
        );
    } else {
        source.push_str("(deny network*)");
    }
    source.push_str("(deny signal (require-not (require-any (target self) (target pgrp))))");
    source.push_str(
        "(deny process-exec (literal \"/usr/bin/open\") (literal \"/bin/launchctl\") \
         (literal \"/usr/bin/osascript\"))",
    );
    let profile = SandboxProfile::new(source);
    profile.validate().map_err(ConfineError::Invalid)?;
    Ok(vec![
        String::from(SANDBOX_EXEC),
        String::from("-p"),
        String::from(profile.source()),
    ])
}

/// The Linux argv prefix: read `reads`, the session's own copy and the `/proc` entries, read
/// and write beneath `tree` and `scratch`, and run behind the seccomp filter in `filter`.
fn landlock(
    reads: &[PathBuf],
    workspace: &Path,
    tree: &str,
    scratch: &str,
    filter: &str,
) -> Result<Vec<String>, ConfineError> {
    let mut rules = LandlockRules::new();
    for root in reads {
        rules.allow(root, PathAccess::Read);
    }
    for entry in PROC_READS {
        rules.allow(entry, PathAccess::Read);
    }
    rules.allow(workspace, PathAccess::Read);
    rules.allow(tree, PathAccess::ReadWrite);
    rules.allow(scratch, PathAccess::ReadWrite);
    rules.validate().map_err(ConfineError::Invalid)?;
    // The session first: setsid execs setpriv, which confines itself and execs the command,
    // so the command and every descendant have no controlling terminal (larry#386).
    let mut prefix = vec![
        String::from(SETSID),
        String::from(SETPRIV),
        String::from("--landlock-access"),
        String::from("fs"),
    ];
    for (path, access) in rules.rules() {
        let list = match access {
            PathAccess::Read => READ_LIST,
            PathAccess::ReadWrite => WRITE_LIST,
            _ => {
                return Err(ConfineError::Invalid(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "an access the confinement does not know",
                )));
            }
        };
        prefix.push(String::from("--landlock-rule"));
        prefix.push(format!("path-beneath:{list}:{}", text(path)?));
    }
    let devices = std::iter::once((DEVICE_LIST, DEVICE_WRITE))
        .chain(DEVICE_READS.map(|device| (DEVICE_READ_LIST, device)));
    for (list, device) in devices {
        prefix.push(String::from("--landlock-rule"));
        prefix.push(format!("path-beneath:{list}:{device}"));
    }
    // A filter needs no_new_privs, so no setuid program lifts it.
    prefix.extend(["--nnp", "--seccomp-filter", filter, "--"].map(String::from));
    Ok(prefix)
}

/// Writes the filter for this processor into `workspace` and returns its path.
fn write_filter(workspace: &Path, network: bool) -> Result<PathBuf, ConfineError> {
    let abi = netfilter::Abi::host().ok_or(ConfineError::Unsupported {
        platform: "this processor",
    })?;
    let path = workspace.join(FILTER_FILE);
    match std::fs::write(&path, netfilter::program(abi, network)) {
        Ok(()) => Ok(path),
        Err(source) => Err(ConfineError::Path { path, source }),
    }
}

/// One workspace's confinement: writes land beneath its tree and scratch directory only,
/// reads stay in the read roots and the session's own copy, and the network is closed unless
/// granted.
#[derive(Debug, Clone)]
pub(crate) struct Confine {
    /// The workspace's work tree, as the kernel resolves it.
    tree: PathBuf,
    /// The workspace's own temporary directory, `TMPDIR` for every command.
    scratch: PathBuf,
    /// The wrapper's argv, which the command's argv follows.
    prefix: Vec<String>,
}

impl Confine {
    /// The confinement of `platform` over `state`, `tree` and `scratch`, all existing
    /// directories, with `reach` beyond them. Nothing is spawned: the estate's validation
    /// refuses a path or a profile that could not confine anything, a tree whose copy is not
    /// beneath the state directory is refused, and a platform with no wrapper is refused.
    pub(crate) fn new(
        platform: Platform,
        state: &Path,
        tree: &Path,
        scratch: &Path,
        reach: Reach<'_>,
    ) -> Result<Self, ConfineError> {
        let state = resolved(state)?;
        let tree = resolved(tree)?;
        // The session's own copy is the one path beneath the state directory a command
        // reads: the workspace lays the tree down beside the clone's git directory and
        // the scratch directory (larry#322, ADR 0081).
        let workspace = tree
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| ConfineError::Path {
                path: tree.clone(),
                source: io::Error::new(
                    io::ErrorKind::NotFound,
                    "the workspace copy is the tree's parent directory",
                ),
            })?;
        if state.starts_with(&workspace) {
            return Err(ConfineError::NotBeneath { workspace, state });
        }
        let scratch = resolved(scratch)?;
        // The scratch must be the copy's own `tmp`: the state, a hidden path or the copy would
        // let a command write what the rules hide and the probe prove nothing (larry#557).
        if scratch.parent() != Some(workspace.as_path()) {
            return Err(ConfineError::Scratch { scratch, workspace });
        }
        let prefix = match platform {
            Platform::Macos => seatbelt(
                text(&state)?,
                text(&workspace)?,
                text(&tree)?,
                text(&scratch)?,
                &read_roots(&MACOS_SYSTEM, &state, reach)?,
                reach.network,
            )?,
            Platform::Linux => {
                let mut system = LINUX_SYSTEM.to_vec();
                if reach.network {
                    system.push(LINUX_RESOLVER);
                }
                let filter = write_filter(&workspace, reach.network)?;
                landlock(
                    &read_roots(&system, &state, reach)?,
                    &workspace,
                    text(&tree)?,
                    text(&scratch)?,
                    text(&filter)?,
                )?
            }
            Platform::Other => {
                return Err(ConfineError::Unsupported {
                    platform: platform.name(),
                });
            }
        };
        Ok(Self {
            tree,
            scratch,
            prefix,
        })
    }

    /// The directory every command runs in.
    pub(crate) fn tree(&self) -> &Path {
        self.tree.as_path()
    }

    /// The directory `TMPDIR` names for every command.
    pub(crate) fn scratch(&self) -> &Path {
        self.scratch.as_path()
    }

    /// `argv` behind the wrapper, so the kernel confines it and everything it forks.
    pub(crate) fn wrap(&self, argv: &[String]) -> Vec<String> {
        let mut wrapped = self.prefix.clone();
        wrapped.extend_from_slice(argv);
        wrapped
    }

    /// Proves this host enforces it before the model is called: a write beneath the
    /// scratch directory lands, a write beside the workspace is refused and leaves
    /// nothing. A wrapper that is missing, refuses to run or lets the second write
    /// through is [`ConfineError::Probe`], never a command run bare.
    pub(crate) fn probe(&self, path_env: &str) -> Result<(), ConfineError> {
        let outside = match self.scratch.parent() {
            Some(parent) => parent.join("probe-outside"),
            None => {
                return Err(ConfineError::Probe {
                    detail: String::from("the workspace has no parent directory"),
                });
            }
        };
        let allowed = self.scratch.join("probe-inside");
        // `setpriv` opens each rule path before it confines, so a tree or scratch gone since the
        // confinement was built is refused here naming it, not as the wrapper's exit (larry#557).
        for path in [self.tree.as_path(), self.scratch.as_path()] {
            std::fs::metadata(path).map_err(|source| ConfineError::Path {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let argv = self.wrap(&[
            String::from("/bin/sh"),
            String::from("-c"),
            String::from(PROBE_SCRIPT),
            String::from("sh"),
            text(&allowed)?.to_owned(),
            text(&outside)?.to_owned(),
        ]);
        let Some((program, arguments)) = argv.split_first() else {
            return Err(ConfineError::Probe {
                detail: String::from("the probe has no argv"),
            });
        };
        let ran = Command::new(program)
            .args(arguments)
            .current_dir(&self.tree)
            .env_clear()
            .env("PATH", path_env)
            .stdin(Stdio::null())
            .output();
        let landed = outside.exists();
        let cleaned = std::fs::remove_file(&outside).or_else(ignore_missing);
        let cleaned_inside = std::fs::remove_file(&allowed).or_else(ignore_missing);
        let output = ran.map_err(|source| ConfineError::Probe {
            detail: format!("{program} did not start: {source}"),
        })?;
        let probe_io = |source: io::Error| ConfineError::Probe {
            detail: format!("the probe's files could not be removed: {source}"),
        };
        cleaned.map_err(probe_io)?;
        cleaned_inside.map_err(probe_io)?;
        match (output.status.code(), landed) {
            (Some(0), false) => Ok(()),
            (Some(3), _) | (Some(0), true) => Err(ConfineError::Probe {
                detail: String::from("a write beside the workspace was not refused"),
            }),
            (Some(2), _) => Err(ConfineError::Probe {
                detail: String::from("a write inside the workspace was refused"),
            }),
            (_, _) => {
                let mut stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                clip(&mut stderr, PROBE_STDERR);
                Err(ConfineError::Probe {
                    detail: format!("{program} exited {:?}: {stderr}", output.status.code()),
                })
            }
        }
    }
}

/// A file that is already gone is a clean probe.
fn ignore_missing(error: io::Error) -> io::Result<()> {
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

/// Seeded simulations of the confinement's argv, refusals and enforcement.
#[cfg(test)]
#[path = "sim_confine.rs"]
mod sim;
