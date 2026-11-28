//! One command's cgroup v2 slice, under the cgroup the host delegated to Larry (larry#499).
//! A cgroup bounds the whole command, which an rlimit cannot: `memory.max` and
//! `pids.max` count every process in it, and the kernel records each time one was passed.
//!
//! Delegation is the kernel's own rule (cgroup-v2.rst, "Delegation" and "No Internal Process
//! Constraint"): Larry uses only a cgroup it can write, that holds the `memory` and `pids`
//! controllers and no process but itself and the command it holds (`systemd-run --scope -p
//! Delegate=yes`, a unit with `Delegate=yes`). It moves both into a `larry-host` leaf there
//! and makes one sibling per command. A host that delegates none is a typed [`NotDelegated`]
//! in every report, never silence. `lgwks_std::CgroupScope` creates only under the mount and
//! sets no limit (logicalworks-crates#1175).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lgwks_bot::kernel::clock::Clock;
use lgwks_macros::Error;
use lgwks_std::json::{Value, json};

use super::rlimit::{CommandLimits, Which};
use super::run::await_gone;

/// The cgroup v2 mount.
const MOUNT: &str = "/sys/fs/cgroup";

/// The kernel's list of this process's cgroups; the v2 line is `0::<path>`.
const OWN: &str = "/proc/self/cgroup";

/// The leaf Larry moves itself into, so the delegated cgroup holds no process of its own.
const HOST_LEAF: &str = "larry-host";

/// Bytes in one MiB.
const MIB: u64 = 1_048_576;

/// `EBUSY`: a cgroup with a member still in it cannot be removed.
const EBUSY: i32 = 16;

/// Why this host gave a command no slice of its own.
#[derive(Debug, Error)]
pub(super) enum NotDelegated {
    /// The host has no cgroup v2 hierarchy Larry can read.
    #[error("no cgroup v2 hierarchy: {0}")]
    NoHierarchy(#[source] io::Error),
    /// Larry's cgroup holds other processes, so it was not delegated to Larry.
    #[error("the cgroup holds other processes")]
    Shared,
    /// The `memory` and `pids` controllers do not reach Larry's cgroup.
    #[error("the memory and pids controllers are not delegated")]
    NoControllers,
    /// The kernel refused a write, most often because the cgroup belongs to another user.
    #[error("the cgroup refused {file}: {cause}")]
    Refused {
        /// The file or directory.
        file: &'static str,
        /// Why.
        #[source]
        cause: io::Error,
    },
    /// A step was refused and the half-made cgroup could not be removed either.
    #[error("{first}; its cgroup stayed: {cause}")]
    Left {
        /// The refused step.
        first: Box<NotDelegated>,
        /// Why the removal failed.
        #[source]
        cause: io::Error,
    },
}

/// Where Larry stands in the cgroup tree.
#[derive(Debug)]
pub(super) struct Host {
    /// The mount, `/sys/fs/cgroup`.
    pub(super) mount: PathBuf,
    /// Larry's own cgroup below the mount, as `/proc/self/cgroup` spells it.
    pub(super) own: String,
    /// Larry's process id.
    pub(super) pid: u32,
}

impl Host {
    /// This process, read from the kernel.
    ///
    /// # Errors
    ///
    /// [`NotDelegated::NoHierarchy`] when the kernel lists no v2 cgroup.
    pub(super) fn read() -> Result<Host, NotDelegated> {
        let listed = fs::read_to_string(OWN).map_err(NotDelegated::NoHierarchy)?;
        Ok(Host {
            mount: PathBuf::from(MOUNT),
            own: unified(&listed)?,
            pid: std::process::id(),
        })
    }
}

/// The v2 cgroup in a `/proc/<pid>/cgroup` listing.
///
/// # Errors
///
/// [`NotDelegated::NoHierarchy`] when no line is `0::<path>`: a v1 host.
fn unified(listed: &str) -> Result<String, NotDelegated> {
    listed
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::to_owned)
        .ok_or_else(|| NotDelegated::NoHierarchy(io::Error::other("no 0:: line")))
}

/// One command's cgroup.
#[derive(Debug)]
pub(super) struct Slice {
    /// Its directory.
    dir: PathBuf,
}

/// A slice named for the command's group `pgid`, under the delegated cgroup, with `limits`
/// set and the group's leader inside. The leader is still held at its start gate, so every
/// process the command starts is born in the slice.
///
/// # Errors
///
/// [`NotDelegated`] when the host delegates no cgroup or refuses any step; a slice made and
/// then refused a step is removed.
pub(super) fn open(host: &Host, pgid: i32, limits: CommandLimits) -> Result<Slice, NotDelegated> {
    let root = delegated(host, pgid)?;
    let dir = root.join(format!("larry-cmd-{}-{pgid}", host.pid));
    fs::create_dir(&dir).map_err(refused("the command's cgroup"))?;
    let slice = Slice { dir };
    match slice.fill(pgid, limits) {
        Ok(()) => Ok(slice),
        Err(error) => match fs::remove_dir(&slice.dir) {
            Ok(()) => Err(error),
            Err(cause) => Err(NotDelegated::Left {
                first: Box::new(error),
                cause,
            }),
        },
    }
}

/// The delegated cgroup commands get their slices in, moving Larry into its leaf the first
/// time. `leader` is the command already held at its gate, born in Larry's cgroup.
fn delegated(host: &Host, leader: i32) -> Result<PathBuf, NotDelegated> {
    let own = host.mount.join(host.own.trim_start_matches('/'));
    let root = match own.parent().filter(|_| own.ends_with(HOST_LEAF)) {
        Some(parent) => parent.to_path_buf(),
        None => {
            claim(&own, host.pid, leader)?;
            own
        }
    };
    write(&root, "cgroup.subtree_control", "+memory +pids")?;
    Ok(root)
}

/// Moves this process and its held command `leader` into `own`'s leaf, only when `own` has
/// the controllers and nothing but those two: a shared cgroup is another's to arrange. A
/// first command that races another's is refused the same way.
fn claim(own: &Path, pid: u32, leader: i32) -> Result<(), NotDelegated> {
    let controllers =
        fs::read_to_string(own.join("cgroup.controllers")).map_err(NotDelegated::NoHierarchy)?;
    let listed = |wanted: &str| controllers.split_whitespace().any(|name| name == wanted);
    if !["memory", "pids"].into_iter().all(listed) {
        return Err(NotDelegated::NoControllers);
    }
    let members =
        fs::read_to_string(own.join("cgroup.procs")).map_err(NotDelegated::NoHierarchy)?;
    let (me, leader) = (pid.to_string(), leader.to_string());
    let ours = [me.as_str(), leader.as_str()];
    if !members
        .split_whitespace()
        .all(|member| ours.contains(&member))
    {
        return Err(NotDelegated::Shared);
    }
    let leaf = own.join(HOST_LEAF);
    fs::create_dir_all(&leaf).map_err(refused("the larry-host leaf"))?;
    // The kernel takes one process a write.
    write(&leaf, "cgroup.procs", &me)?;
    write(&leaf, "cgroup.procs", &leader)
}

/// The refusal of `file`.
fn refused(file: &'static str) -> impl Fn(io::Error) -> NotDelegated {
    move |cause| NotDelegated::Refused { file, cause }
}

/// Writes `value` to the control file `file` of `dir`.
fn write(dir: &Path, file: &'static str, value: &str) -> Result<(), NotDelegated> {
    fs::write(dir.join(file), value).map_err(refused(file))
}

/// The count in the control file `file` of `dir`: the value after `key` in a flat keyed
/// file, or the whole file when `key` is empty.
///
/// # Errors
///
/// The read's own error, and `InvalidData` for a missing key or a value that is no number.
fn count(dir: &Path, file: &str, key: &str) -> io::Result<u64> {
    let text = fs::read_to_string(dir.join(file))?;
    let value = if key.is_empty() {
        Some(text.as_str())
    } else {
        text.lines()
            .filter_map(|line| line.split_once(' '))
            .find(|&(name, _)| name == key)
            .map(|(_, value)| value)
    };
    value
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the key is missing"))?
        .trim()
        .parse()
        .map_err(|cause| io::Error::new(io::ErrorKind::InvalidData, cause))
}

/// A count as the report shows it: the number, or why it could not be read.
fn shown(read: &io::Result<u64>) -> Value {
    match *read {
        Ok(number) => json!(number),
        Err(ref cause) => json!(cause.to_string()),
    }
}

/// What a finished command's slice recorded.
#[derive(Debug)]
pub(super) struct Closed {
    /// The report's `cgroup` object.
    pub(super) report: Value,
    /// The limits the kernel says the command passed.
    pub(super) exceeded: Vec<Which>,
}

impl Slice {
    /// Sets the limits and moves the held leader in. Swap is refused where the host
    /// accounts it, so `memory.max` is the whole memory; one OOM kill ends the whole slice.
    fn fill(&self, pgid: i32, limits: CommandLimits) -> Result<(), NotDelegated> {
        let bytes = limits.get(Which::Memory).saturating_mul(MIB);
        write(&self.dir, "memory.max", &bytes.to_string())?;
        // A host that accounts no swap has no such file; a file that cannot be looked at
        // refuses the slice rather than leaving swap unbounded.
        let swap = self.dir.join("memory.swap.max");
        if swap.try_exists().map_err(refused("memory.swap.max"))? {
            write(&self.dir, "memory.swap.max", "0")?;
        }
        write(&self.dir, "memory.oom.group", "1")?;
        write(&self.dir, "pids.max", &limits.get(Which::Tasks).to_string())?;
        write(&self.dir, "cgroup.procs", &pgid.to_string())
    }

    /// Reads what the kernel recorded, kills whatever is still in the slice (a child that
    /// left the process group is still here) and removes it, waiting on `clock` no longer
    /// than a process group is given. A slice that stays is named in the report.
    pub(super) fn close(self, clock: &Clock, limits: CommandLimits) -> Closed {
        let oom_kills = count(&self.dir, "memory.events", "oom_kill");
        let refused_tasks = count(&self.dir, "pids.events", "max");
        // `memory.peak` is Linux 5.19; an older kernel names the missing file.
        let peak = count(&self.dir, "memory.peak", "");
        let exceeded = [(Which::Memory, &oom_kills), (Which::Tasks, &refused_tasks)]
            .into_iter()
            .filter(|&(_, read)| matches!(*read, Ok(events) if events > 0))
            .map(|(which, _)| which)
            .collect();
        let left = match self.remove(clock) {
            Ok(()) => Value::Null,
            Err(cause) => json!(cause.to_string()),
        };
        Closed {
            report: json!({
                "state": "applied",
                "memory_mib": limits.get(Which::Memory),
                "tasks": limits.get(Which::Tasks),
                "memory_peak_bytes": shown(&peak),
                "oom_kills": shown(&oom_kills),
                "refused_tasks": shown(&refused_tasks),
                "left": left,
            }),
            exceeded,
        }
    }

    /// Kills the slice and removes it once its last member is gone.
    fn remove(&self, clock: &Clock) -> io::Result<()> {
        // A kernel before 5.14 has no `cgroup.kill`: the group kill already ran, and the
        // removal below says whether anything stayed.
        let killed = fs::write(self.dir.join("cgroup.kill"), "1");
        let gone = await_gone(clock, || match fs::remove_dir(&self.dir) {
            Ok(()) => Ok(false),
            Err(error) if error.raw_os_error() == Some(EBUSY) => Ok(true),
            Err(error) => Err(error),
        })?;
        if gone {
            return Ok(());
        }
        killed?;
        Err(io::Error::other("the command's cgroup still has members"))
    }
}

/// Where one command stands: in its own slice, or outside one with the report's reason.
#[derive(Debug)]
pub(super) enum Admitted {
    /// In its slice.
    In(Slice),
    /// In none: the report's `cgroup` object.
    Outside(Value),
}

/// Puts the held leader of group `pgid` in a slice of its own, where this host delegates
/// one. Only Linux has cgroups: another host is `unsupported` and its rlimits alone hold.
pub(super) fn admit(pgid: i32, limits: CommandLimits) -> Admitted {
    if !cfg!(target_os = "linux") {
        return Admitted::Outside(json!({ "state": "unsupported" }));
    }
    match Host::read().and_then(|host| open(&host, pgid, limits)) {
        Ok(slice) => Admitted::In(slice),
        Err(why) => {
            Admitted::Outside(json!({ "state": "not_delegated", "reason": why.to_string() }))
        }
    }
}

impl Admitted {
    /// Closes the slice, if there is one, and says what it recorded.
    pub(super) fn close(self, clock: &Clock, limits: CommandLimits) -> Closed {
        match self {
            Self::In(slice) => slice.close(clock, limits),
            Self::Outside(report) => Closed {
                report,
                exceeded: Vec::new(),
            },
        }
    }
}

/// Seeded simulations of the delegation decision over a stand-in tree (larry#499).
#[cfg(test)]
#[path = "sim_cgroup.rs"]
mod sim;
