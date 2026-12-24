//! What the start gate sets a command's limits from, and what the kernel says the command passed
//! (larry#499): `setrlimit(2)`, `ulimit` and the signals behind them, so Unix alone.

use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;

use lgwks_std::json::{Value, json};

use super::{CommandLimits, Which};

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

impl CommandLimits {
    /// The six words the start gate sets this row from: the CPU soft and hard seconds, the
    /// file size in 512-byte blocks, the open files, the address space in KiB and the
    /// processes, which the gate sets last, after its last fork. The CPU and address space
    /// words are `-`, set nothing, where the kernel holds neither (`holds`).
    pub(in crate::executor) fn gate_words(self, holds: bool) -> [String; 6] {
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
pub(in crate::executor) const fn holds_space_and_time() -> bool {
    cfg!(not(target_os = "macos"))
}

/// The limit the kernel's signal says the command's leader passed, if it says one. A command
/// killed for another reason, or whose shell turned a child's signal into an exit code, names
/// none: only kernel evidence is a typed refusal.
pub(in crate::executor) fn signalled(status: ExitStatus) -> Option<Which> {
    match status.signal() {
        Some(SIGXCPU) => Some(Which::Cpu),
        Some(SIGXFSZ) => Some(Which::FileSize),
        _ => None,
    }
}

/// What the report says one command ran under: the rlimits the gate set, `null` for one this
/// kernel does not take, its cgroup as `slice` tells it and every limit it passed.
pub(in crate::executor) fn record(
    limits: CommandLimits,
    slice: &Value,
    exceeded: &[Which],
) -> Value {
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
