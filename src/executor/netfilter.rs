//! The seccomp filter a confined Linux command runs behind (larry#498). Landlock confines
//! paths, not sockets, and `setpriv` offers no Landlock network rule, so the filter refuses
//! `socket(2)`. With the network closed no socket of any family is made. With it granted every
//! family but `AF_UNIX` is, because a pathname socket (a desktop bus, a container engine) runs
//! work outside the confinement. `io_uring_setup(2)` is refused in both, since a ring makes
//! sockets without that call. `socketpair(2)` is its own call and stays, so a command's own
//! pipes work. Source: seccomp(2), the kernel's BPF filter documentation, `linux/audit.h`.

/// `BPF_LD | BPF_W | BPF_ABS`: load one word of the call's data.
const LOAD: u16 = 0x20;
/// `BPF_JMP | BPF_JEQ | BPF_K`.
const JUMP_EQUAL: u16 = 0x15;
/// `BPF_JMP | BPF_JGE | BPF_K`.
const JUMP_AT_LEAST: u16 = 0x35;
/// `BPF_RET | BPF_K`.
const RETURN: u16 = 0x06;

/// `SECCOMP_RET_ALLOW`.
const ALLOW: u32 = 0x7fff_0000;
/// `SECCOMP_RET_KILL_PROCESS`: a call made through another system call table.
const KILL: u32 = 0x8000_0000;
/// `SECCOMP_RET_ERRNO | EPERM`.
const REFUSE: u32 = 0x0005_0001;

/// Where `seccomp_data` holds the call number.
const CALL_NUMBER: u32 = 0;
/// Where `seccomp_data` holds the audit architecture.
const ARCHITECTURE: u32 = 4;
/// Where `seccomp_data` holds the low word of the first argument on a little-endian host.
const FIRST_ARGUMENT: u32 = 16;

/// The address family of a local socket.
const AF_UNIX: u32 = 1;
/// `io_uring_setup`, the same number on every table this filter is written for.
const IO_URING_SETUP: u32 = 425;

/// The system call table a filter is written against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Abi {
    /// Its `AUDIT_ARCH_*` value.
    pub(super) audit: u32,
    /// The number of `socket` on it.
    pub(super) socket: u32,
    /// The first number of a second table under the same audit value (x32), refused whole.
    pub(super) second_table: Option<u32>,
}

/// The x86_64 table.
pub(super) const X86_64: Abi = Abi {
    audit: 0xC000_003E,
    socket: 41,
    second_table: Some(0x4000_0000),
};

/// The aarch64 table.
pub(super) const AARCH64: Abi = Abi {
    audit: 0xC000_00B7,
    socket: 198,
    second_table: None,
};

impl Abi {
    /// The table this binary calls through, or `None` when no filter is written for it.
    pub(super) const fn host() -> Option<Self> {
        if cfg!(target_arch = "x86_64") {
            Some(X86_64)
        } else if cfg!(target_arch = "aarch64") {
            Some(AARCH64)
        } else {
            None
        }
    }
}

/// One `struct sock_filter`.
fn instruction(code: u16, on_true: u8, on_false: u8, operand: u32) -> [u8; 8] {
    let [code_low, code_high] = code.to_le_bytes();
    let [first, second, third, fourth] = operand.to_le_bytes();
    [
        code_low, code_high, on_true, on_false, first, second, third, fourth,
    ]
}

/// The filter for `abi` as `setpriv --seccomp-filter` reads it: an array of `sock_filter`.
/// `network` says whether the task holds a network grant.
pub(super) fn program(abi: Abi, network: bool) -> Vec<u8> {
    // A jump counts the instructions it skips. The tail ends in the refusal, `to_refusal`
    // instructions past its first.
    let (to_refusal, tail) = if network {
        (
            4_u8,
            vec![
                instruction(JUMP_EQUAL, 0, 2, abi.socket),
                instruction(LOAD, 0, 0, FIRST_ARGUMENT),
                instruction(JUMP_EQUAL, 1, 0, AF_UNIX),
                instruction(RETURN, 0, 0, ALLOW),
                instruction(RETURN, 0, 0, REFUSE),
            ],
        )
    } else {
        (
            2_u8,
            vec![
                instruction(JUMP_EQUAL, 1, 0, abi.socket),
                instruction(RETURN, 0, 0, ALLOW),
                instruction(RETURN, 0, 0, REFUSE),
            ],
        )
    };
    let mut filter = vec![
        instruction(LOAD, 0, 0, ARCHITECTURE),
        instruction(JUMP_EQUAL, 1, 0, abi.audit),
        instruction(RETURN, 0, 0, KILL),
        instruction(LOAD, 0, 0, CALL_NUMBER),
    ];
    if let Some(first) = abi.second_table {
        // One more than the `IO_URING_SETUP` check, which sits between this jump and the tail.
        filter.push(instruction(
            JUMP_AT_LEAST,
            to_refusal.saturating_add(1),
            0,
            first,
        ));
    }
    filter.push(instruction(JUMP_EQUAL, to_refusal, 0, IO_URING_SETUP));
    filter.extend(tail);
    filter.concat()
}

#[cfg(test)]
mod tests {
    //! The filter's bytes run by a reference interpreter of the four classic BPF instructions it
    //! uses, judged call by call against the rule written out in Rust. Sources: seccomp(2),
    //! the kernel's BPF filter documentation.

    use lgwks_std::seeded::Seeded;

    use super::{AARCH64, ALLOW, Abi, KILL, REFUSE, X86_64, program};
    use crate::sim_error::SimError;

    /// Seeds per filter.
    const SEEDS: u64 = 4096;

    /// What the filter answers for one call.
    fn run(filter: &[u8], number: u32, audit: u32, argument: u32) -> Result<u32, SimError> {
        let (instructions, rest) = filter.as_chunks::<8>();
        assert!(rest.is_empty(), "whole instructions only");
        let mut at = 0_usize;
        let mut accumulator = 0_u32;
        // Classic BPF jumps forward only, so no run takes more steps than there are instructions.
        for _ in instructions {
            let &[low, high, on_true, on_false, first, second, third, fourth] = instructions
                .get(at)
                .ok_or(SimError::Missing("an instruction inside the filter"))?;
            let operand = u32::from_le_bytes([first, second, third, fourth]);
            at = at.saturating_add(1);
            let jump = |taken: bool| usize::from(if taken { on_true } else { on_false });
            match u16::from_le_bytes([low, high]) {
                0x20 => {
                    accumulator = match operand {
                        0 => number,
                        4 => audit,
                        16 => argument,
                        _ => return Err(SimError::Missing("a word the sim knows")),
                    };
                }
                0x15 => at = at.saturating_add(jump(accumulator == operand)),
                0x35 => at = at.saturating_add(jump(accumulator >= operand)),
                0x06 => return Ok(operand),
                _ => return Err(SimError::Missing("an instruction the sim knows")),
            }
        }
        Err(SimError::Missing("a return"))
    }

    /// The rule the filter must hold.
    fn reference(abi: Abi, network: bool, number: u32, audit: u32, argument: u32) -> u32 {
        let foreign_table = abi.second_table.is_some_and(|first| number >= first);
        let local = argument == 1;
        if audit != abi.audit {
            KILL
        } else if foreign_table || number == 425 || (number == abi.socket && (!network || local)) {
            REFUSE
        } else {
            ALLOW
        }
    }

    /// For every seed, on both tables, with the network closed and granted, a drawn call gets
    /// the reference's answer: no socket without a grant, no local socket with one, no ring,
    /// no second table, no other architecture.
    #[test]
    fn sim_netfilter_decides_as_the_reference_for_every_seed() -> Result<(), SimError> {
        for abi in [X86_64, AARCH64] {
            for network in [false, true] {
                let filter = program(abi, network);
                for seed in 0..SEEDS {
                    let mut rng = Seeded::from_seed(seed);
                    let numbers = [
                        abi.socket,
                        abi.socket.saturating_add(1),
                        424,
                        425,
                        426,
                        0,
                        0x3fff_ffff,
                        0x4000_0000,
                        0x4000_0000 | abi.socket,
                        u32::try_from(rng.below(600)?)?,
                    ];
                    let number = *numbers
                        .get(rng.index(numbers.len())?)
                        .ok_or(SimError::Missing("a number"))?;
                    let audit = match rng.below(8)? {
                        0 => X86_64.audit ^ AARCH64.audit ^ abi.audit,
                        1 => 0x4000_0028,
                        _ => abi.audit,
                    };
                    let argument = u32::try_from(rng.below(18)?)?;
                    assert_eq!(
                        run(&filter, number, audit, argument)?,
                        reference(abi, network, number, audit, argument),
                        "seed {seed}: {abi:?} network {network} call {number} audit {audit:#x} first {argument}"
                    );
                }
            }
        }
        Ok(())
    }

    /// The tables carry the values `linux/audit.h` and each `unistd.h` give them, and this
    /// host's is the one of its own architecture.
    #[test]
    fn netfilter_tables_are_the_kernels() {
        assert_eq!(
            (X86_64.audit, X86_64.socket, X86_64.second_table),
            (0xC000_003E, 41, Some(0x4000_0000))
        );
        assert_eq!(
            (AARCH64.audit, AARCH64.socket, AARCH64.second_table),
            (0xC000_00B7, 198, None)
        );
        let own = if cfg!(target_arch = "x86_64") {
            X86_64
        } else {
            AARCH64
        };
        assert_eq!(Abi::host(), Some(own));
    }
}
