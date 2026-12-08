//! The limits every command runs under (larry#499, ADR 0181): the tenant's row, the words
//! the start gate sets them from, and what one command's result says was set and passed.
//!
//! Nothing here sets a limit itself. `pre_exec` is unsafe code, which the workspace forbids,
//! so the gate shell (`run::hold`) calls the `ulimit` builtin, setrlimit(2), before it becomes
//! the command, and `cgroup` holds the command's slice (logicalworks-crates#1175).

use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;

use lgwks_macros::Error;
use lgwks_std::json::{Map, Value, json};

/// The signal a process past its CPU soft limit is sent (setrlimit(2)).
const SIGXCPU: i32 = 24;

/// The signal a write past the file size limit is sent (setrlimit(2)).
const SIGXFSZ: i32 = 25;

/// CPU seconds between the soft limit, whose signal names it, and the hard kill.
const CPU_GRACE: u64 = 5;

/// 512-byte blocks in one MiB: the unit of `ulimit -f` in a POSIX shell.
const BLOCKS_PER_MIB: u64 = 2_048;

/// KiB in one MiB: the unit of `ulimit -v`.
const KIB_PER_MIB: u64 = 1_024;

/// One limit a tenant's row holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    /// `RLIMIT_AS`, the virtual memory of one process.
    AddressSpace,
    /// `RLIMIT_CPU`, the processor time of one process.
    Cpu,
    /// `RLIMIT_NPROC`, the processes of the user the command may fork up to.
    Processes,
    /// `RLIMIT_NOFILE`, the open descriptors of one process.
    OpenFiles,
    /// `RLIMIT_FSIZE`, the size of any one file a process writes.
    FileSize,
    /// The cgroup's `memory.max`, the memory of the whole command.
    Memory,
    /// The cgroup's `pids.max`, the processes and threads of the whole command.
    Tasks,
    /// The reports of keyed runs the store keeps for the tenant (larry#781).
    ReportRows,
    /// The bytes of those reports.
    ReportMib,
    /// The days one of them is kept, after which a retry of its key runs again.
    ReportDays,
    /// The rows of recovered or refused run evidence the store keeps for the tenant
    /// (larry#502).
    EvidenceRows,
    /// The bytes of that evidence.
    EvidenceMib,
    /// The days each row is kept, after which a retry of its run may run again.
    EvidenceDays,
}

impl Which {
    /// Every limit, in the order the row holds them.
    pub(super) const ALL: [Which; 13] = [
        Which::AddressSpace,
        Which::Cpu,
        Which::Processes,
        Which::OpenFiles,
        Which::FileSize,
        Which::Memory,
        Which::Tasks,
        Which::ReportRows,
        Which::ReportMib,
        Which::ReportDays,
        Which::EvidenceRows,
        Which::EvidenceMib,
        Which::EvidenceDays,
    ];

    /// The one spelling `larry limits`, the store's column and a report use, with the least
    /// and the most a row may hold: below the least a command cannot start.
    const fn spec(self) -> (&'static str, u64, u64) {
        match self {
            Self::AddressSpace => ("address_space_mib", 64, 1_048_576),
            Self::Cpu => ("cpu_seconds", 1, 86_400),
            Self::Processes => ("processes", 1, 1_000_000),
            Self::OpenFiles => ("open_files", 16, 1_048_576),
            Self::FileSize => ("file_size_mib", 1, 1_048_576),
            Self::Memory => ("memory_mib", 16, 1_048_576),
            Self::Tasks => ("tasks", 4, 1_000_000),
            Self::ReportRows => ("report_rows", 1, 1_000_000),
            Self::ReportMib => ("report_mib", 1, 1_048_576),
            Self::ReportDays => ("report_days", 1, 36_500),
            Self::EvidenceRows => ("evidence_rows", 1, 1_000_000),
            Self::EvidenceMib => ("evidence_mib", 1, 1_048_576),
            Self::EvidenceDays => ("evidence_days", 1, 36_500),
        }
    }

    /// The limit's name.
    pub(super) const fn name(self) -> &'static str {
        self.spec().0
    }
}

/// Why a limit was refused; nothing is stored and nothing runs.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LimitError {
    /// A word is not `name=value` over one of the thirteen names.
    #[error(
        "limit `{given}` is not name=value; the names are address_space_mib, cpu_seconds, \
         processes, open_files, file_size_mib, memory_mib, tasks, report_rows, report_mib, \
         report_days, evidence_rows, evidence_mib and evidence_days"
    )]
    NoSuchLimit {
        /// The word as given.
        given: String,
    },
    /// A value is not a whole number inside the limit's bounds.
    #[error("limit {name} must be a whole number in {least}..={most}, not `{value}`")]
    OutOfRange {
        /// The limit.
        name: &'static str,
        /// The least it may be.
        least: u64,
        /// The most it may be.
        most: u64,
        /// The value as given or as stored.
        value: String,
    },
    /// A value is no whole number at all.
    #[error("limit {name} is not a whole number: `{value}`: {cause}")]
    NotANumber {
        /// The limit.
        name: &'static str,
        /// The value as given.
        value: String,
        /// Why it is no number.
        #[source]
        cause: std::num::ParseIntError,
    },
    /// A stored or storable value does not fit the store's or the limit's number.
    #[error("limit {name} holds a number out of range: {cause}")]
    Unstorable {
        /// The limit.
        name: &'static str,
        /// Why the number does not fit.
        #[source]
        cause: std::num::TryFromIntError,
    },
}

/// One tenant's row: what each command it runs may use and what the store keeps for it, in
/// `Which::ALL` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommandLimits {
    /// One value per limit.
    values: [u64; 13],
}

impl CommandLimits {
    /// What a tenant's row holds until `larry limits` changes it: 8 GiB of address space,
    /// one hour of CPU, 8,192 processes, 4,096 open files, 4 GiB per file, 4 GiB of memory
    /// and 4,096 tasks a command; 100,000 kept reports of 4 GiB in all, each for 30 days, and
    /// 100,000 rows of run evidence of 4 GiB in all, each for 30 days (larry#781, larry#502).
    /// An allocation or a file of 10 GiB is past it.
    pub(super) const SHIPPED: CommandLimits = CommandLimits {
        values: [
            8_192, 3_600, 8_192, 4_096, 4_096, 4_096, 4_096, 100_000, 4_096, 30, 100_000, 4_096, 30,
        ],
    };

    /// The value of one limit.
    pub(super) fn get(self, which: Which) -> u64 {
        let [
            space,
            cpu,
            processes,
            files,
            file,
            memory,
            tasks,
            rows,
            mib,
            days,
            evidence_rows,
            evidence_mib,
            evidence_days,
        ] = self.values;
        match which {
            Which::AddressSpace => space,
            Which::Cpu => cpu,
            Which::Processes => processes,
            Which::OpenFiles => files,
            Which::FileSize => file,
            Which::Memory => memory,
            Which::Tasks => tasks,
            Which::ReportRows => rows,
            Which::ReportMib => mib,
            Which::ReportDays => days,
            Which::EvidenceRows => evidence_rows,
            Which::EvidenceMib => evidence_mib,
            Which::EvidenceDays => evidence_days,
        }
    }

    /// This row with one limit changed.
    ///
    /// # Errors
    ///
    /// [`LimitError::OutOfRange`] for a value outside the limit's bounds.
    pub(super) fn with(mut self, which: Which, value: u64) -> Result<CommandLimits, LimitError> {
        let (_, least, most) = which.spec();
        if !(least..=most).contains(&value) {
            return Err(out_of_range(which, &value.to_string()));
        }
        for (slot, held) in self.values.iter_mut().zip(Which::ALL) {
            if held == which {
                *slot = value;
            }
        }
        Ok(self)
    }

    /// This row with the one `name=value` word applied.
    ///
    /// # Errors
    ///
    /// [`LimitError`] for an unknown name or a value outside its bounds.
    pub(super) fn applied(self, word: &str) -> Result<CommandLimits, LimitError> {
        let unknown = || LimitError::NoSuchLimit {
            given: word.to_owned(),
        };
        let (name, text) = word.split_once('=').ok_or_else(unknown)?;
        let which = Which::ALL
            .into_iter()
            .find(|which| which.name() == name)
            .ok_or_else(unknown)?;
        let value = text
            .parse::<u64>()
            .map_err(|cause| LimitError::NotANumber {
                name: which.name(),
                value: text.to_owned(),
                cause,
            })?;
        self.with(which, value)
    }

    /// The row as one JSON object, a member per limit.
    pub(super) fn listed(self) -> Value {
        let members: Map = Which::ALL
            .into_iter()
            .map(|which| (which.name().to_owned(), json!(self.get(which))))
            .collect();
        Value::Object(members)
    }

    /// The six words the start gate sets this row from: the CPU soft and hard seconds, the
    /// file size in 512-byte blocks, the open files, the address space in KiB and the
    /// processes, which the gate sets last, after its last fork. The CPU and address space
    /// words are `-`, set nothing, where the kernel holds neither (`holds`).
    pub(super) fn gate_words(self, holds: bool) -> [String; 6] {
        let cpu = self.get(Which::Cpu);
        let space = self.get(Which::AddressSpace).saturating_mul(KIB_PER_MIB);
        let held = |value: u64| {
            if holds {
                value.to_string()
            } else {
                String::from("-")
            }
        };
        [
            held(cpu),
            held(cpu.saturating_add(CPU_GRACE)),
            self.get(Which::FileSize)
                .saturating_mul(BLOCKS_PER_MIB)
                .to_string(),
            self.get(Which::OpenFiles).to_string(),
            held(space),
            self.get(Which::Processes).to_string(),
        ]
    }
}

/// Whether this host's kernel holds a process to an address space and a CPU time limit.
/// Darwin refuses `RLIMIT_AS` with `EINVAL`, and takes `RLIMIT_CPU` without enforcing it:
/// measured on Darwin 27.3, a shell under a one second limit ran 60 s untouched. So macOS sets
/// neither and the report says `null` for both; the task's timeout is what ends a spin there.
pub(super) const fn holds_space_and_time() -> bool {
    cfg!(not(target_os = "macos"))
}

/// The refusal of `value` for the limit `which`.
fn out_of_range(which: Which, value: &str) -> LimitError {
    let (name, least, most) = which.spec();
    LimitError::OutOfRange {
        name,
        least,
        most,
        value: value.to_owned(),
    }
}

/// The limit the kernel's signal says the command's leader passed, if it says one. A command
/// killed for another reason, or whose shell turned a child's signal into an exit code, names
/// none: only kernel evidence is a typed refusal.
pub(super) fn signalled(status: ExitStatus) -> Option<Which> {
    match status.signal() {
        Some(SIGXCPU) => Some(Which::Cpu),
        Some(SIGXFSZ) => Some(Which::FileSize),
        _ => None,
    }
}

/// What the report says one command ran under: the rlimits the gate set, `null` for one this
/// kernel does not take, its cgroup as `slice` tells it and every limit it passed.
pub(super) fn record(limits: CommandLimits, slice: &Value, exceeded: &[Which]) -> Value {
    let held = |which| {
        if holds_space_and_time() {
            json!(limits.get(which))
        } else {
            Value::Null
        }
    };
    let passed: Vec<&str> = exceeded.iter().map(|which| which.name()).collect();
    json!({
        "address_space_mib": held(Which::AddressSpace),
        "cpu_seconds": held(Which::Cpu),
        "processes": limits.get(Which::Processes),
        "open_files": limits.get(Which::OpenFiles),
        "file_size_mib": limits.get(Which::FileSize),
        "cgroup": slice,
        "exceeded": passed,
    })
}

/// Seeded simulations of the limits a command runs under (larry#499).
#[cfg(test)]
#[path = "sim_limits.rs"]
mod sim;
