//! Whether the kernel would execute a command's program, asked before any wrapper stands in
//! front of it (larry#598, larry#631, ADR 0145, ADR 0154). A wrapper (`setsid`, `setpriv`,
//! `sandbox-exec`) answers an exec failure with an exit code of its own, and libc's `execvp`
//! hands a file the kernel cannot execute to `/bin/sh`, so neither reads back as a failure.
//! Sources: execve(2), execvp(3), IEEE Std 1003.1 8.3, Linux `binfmt_script`, `binfmt_elf` and
//! `binfmt_misc`, and the System V gABI.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
// `run.rs`, which declares this module, refuses to build on a target that is not Unix.
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
// Only the ELF headers are read at an offset; XNU's check needs the head alone.
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::path::Path;

use rustix::fs::{Access, AtFlags, CWD, Mode, OFlags, accessat, openat};
use rustix::io::Errno;

/// Bytes of a file's start the kernel reads to choose how to execute it.
const HEAD_BYTES: u16 = if cfg!(target_os = "macos") { 512 } else { 256 };

/// Interpreters one program may stand on: XNU takes one, a binary; Linux gives up past five.
const INTERPRETERS: u32 = if cfg!(target_os = "macos") { 1 } else { 5 };

/// The kernel's refusal past [`INTERPRETERS`].
const TOO_DEEP: Errno = if cfg!(target_os = "macos") {
    Errno::NOEXEC
} else {
    Errno::LOOP
};

/// Refuses `program` when the kernel would not execute it from `workspace`. A confined command is
/// one with a `scratch` directory of its own; a relative path in its tree names a file the model
/// writes, so it is not looked up and the wrapper's exit judges it.
pub(super) fn startable(
    program: &str,
    scratch: Option<&Path>,
    workspace: &Path,
    path_env: &str,
) -> io::Result<()> {
    let in_the_models_tree =
        scratch.is_some() && program.contains('/') && Path::new(program).is_relative();
    if in_the_models_tree {
        return Ok(());
    }
    looked_up(program, workspace, path_env)
}

/// The lookup execvp(3) would make: a name with a slash is that file; a bare name is the first
/// file of that name on `path_env` the kernel would execute, an empty or relative entry read from
/// the workspace. A name found only as something this user may not run is refused permission, a
/// name found nowhere (the empty name always) is not found, and any other refusal ends the walk.
fn looked_up(program: &str, workspace: &Path, path_env: &str) -> io::Result<()> {
    if program.contains('/') {
        return image(&workspace.join(program), workspace, INTERPRETERS);
    }
    let mut refusal = io::Error::new(
        io::ErrorKind::NotFound,
        "the command's PATH holds no such program",
    );
    // Joined to a PATH entry, the empty name would be the entry itself.
    if program.is_empty() {
        return Err(refusal);
    }
    for directory in std::env::split_paths(path_env) {
        let candidate = workspace.join(directory).join(program);
        let Err(error) = image(&candidate, workspace, INTERPRETERS) else {
            return Ok(());
        };
        let kind = error.kind();
        // execvp goes on past a name that is not there and past one whose interpreter is
        // not; the second is the better answer when nothing later runs.
        if matches!(kind, io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) {
            if refusal.kind() == io::ErrorKind::NotFound && candidate.exists() {
                refusal = error;
            }
        } else if kind == io::ErrorKind::PermissionDenied {
            refusal = error;
        } else {
            return Err(error);
        }
    }
    Err(refusal)
}

/// A regular file this user may execute: what execve(2) asks of a program and of its loader.
fn executable(path: &Path) -> io::Result<()> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a regular file",
        ));
    }
    // The kernel's own answer for this user: modes, ACLs and a `noexec` mount.
    Ok(accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS)?)
}

/// What execve(2) would answer for `path`, run from `workspace` with `left` interpreters to go.
fn image(path: &Path, workspace: &Path, left: u32) -> io::Result<()> {
    executable(path)?;
    // Non-blocking, so a FIFO swapped in since the stat cannot hold the spawn.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = openat(CWD, path, flags, Mode::empty());
    // A file this user may execute and not read is the kernel's alone to judge.
    if matches!(opened, Err(Errno::ACCESS)) {
        return Ok(());
    }
    let file = File::from(opened?);
    let mut head = Vec::new();
    (&file).take(u64::from(HEAD_BYTES)).read_to_end(&mut head)?;
    let Some(after_mark) = head.strip_prefix(b"#!") else {
        return native(&file, &head, path, workspace);
    };
    let named = interpreter(after_mark, head.len() == usize::from(HEAD_BYTES))?;
    let left = left
        .checked_sub(1)
        .ok_or_else(|| io::Error::from(TOO_DEEP))?;
    let under = workspace.join(OsStr::from_bytes(named));
    image(&under, workspace, left).map_err(|error| standing_on("interpreter", &under, error))
}

/// `error` naming the file the program stands on; a bare errno (ENOEXEC, ELOOP) is kept whole.
fn standing_on(role: &str, under: &Path, error: io::Error) -> io::Error {
    let kind = error.kind();
    if matches!(
        kind,
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
    ) {
        io::Error::new(kind, format!("its {role} {under:?}: {error}"))
    } else {
        error
    }
}

/// The interpreter a `#!` line names, cut as the kernel cuts it: after blanks, to the next blank
/// or NUL, a CR being part of the name. A full head with no newline may have cut the name (Linux),
/// and XNU refuses it whatever it cut.
fn interpreter(after_mark: &[u8], head_full: bool) -> io::Result<&[u8]> {
    let unended = head_full && !after_mark.contains(&b'\n');
    after_mark
        .split(|&byte| byte == b'\n')
        .next()
        .and_then(|line| {
            line.split(|&byte| matches!(byte, b' ' | b'\t' | 0))
                .find(|word| !word.is_empty())
                .filter(|name| !(unended && (cfg!(target_os = "macos") || line.ends_with(name))))
        })
        .ok_or_else(|| Errno::NOEXEC.into())
}

/// `EBADARCH` of `sys/errno.h`, XNU's answer for an image of another CPU; `rustix` has no name
/// for it.
const EBADARCH: i32 = 86;

/// There once Rosetta is installed, which is what lets Apple silicon load `x86_64`.
const ROSETTA: &str = "/Library/Apple/usr/libexec/oah/libRosettaRuntime";

/// Where Linux lists the formats registered with `binfmt_misc`.
const BINFMT_MISC: &str = "/proc/sys/fs/binfmt_misc";

/// The image formats this kernel loads: XNU a Mach-O executable of its CPU, Linux an ELF image
/// of its machine or whatever `binfmt_misc` has an interpreter for. Both rules are compiled on
/// every host, so each is simulated wherever the tests run.
fn native(file: &File, head: &[u8], path: &Path, workspace: &Path) -> io::Result<()> {
    if cfg!(target_os = "macos") {
        return mach(head, Path::new(ROSETTA).exists());
    }
    match elf(file, head, workspace) {
        Err(error) if error.raw_os_error() == Some(Errno::NOEXEC.raw_os_error()) => {
            if registered(Path::new(BINFMT_MISC), head, path)? {
                return Ok(());
            }
            Err(error)
        }
        judged => judged,
    }
}

/// Whether this host loads images of `cpu` (`mach/machine.h`): its own, and `x86_64` on Apple
/// silicon with Rosetta.
fn loads(cpu: [u8; 4], rosetta: bool) -> bool {
    const X86_64: u32 = 0x0100_0007;
    const ARM64: u32 = 0x0100_000c;
    let cpu = u32::from_be_bytes(cpu);
    if cfg!(target_arch = "aarch64") {
        cpu == ARM64 || (rosetta && cpu == X86_64)
    } else {
        cpu == X86_64
    }
}

/// XNU's refusals by the head alone (`mach-o/loader.h`, `mach-o/fat.h`): an image for another
/// CPU is EBADARCH, and any other file, a library included, is ENOEXEC.
fn mach(head: &[u8], rosetta: bool) -> io::Result<()> {
    let other_cpu = || Err(io::Error::from_raw_os_error(EBADARCH));
    match *head {
        // A 64-bit image in this host's byte order; its file type 2 is MH_EXECUTE.
        [
            0xcf,
            0xfa,
            0xed,
            0xfe,
            c0,
            c1,
            c2,
            c3,
            _,
            _,
            _,
            _,
            t0,
            t1,
            t2,
            t3,
            ..,
        ] => {
            if !loads([c3, c2, c1, c0], rosetta) {
                return other_cpu();
            }
            if u32::from_le_bytes([t0, t1, t2, t3]) == 2 {
                return Ok(());
            }
            Err(Errno::NOEXEC.into())
        }
        // 32-bit and byte-swapped images are for no CPU of this host.
        [0xce, 0xfa, 0xed, 0xfe, ..] | [0xfe, 0xed, 0xfa, 0xce | 0xcf, ..] => other_cpu(),
        // Universal: big-endian, one slice of the host's is enough.
        [
            0xca,
            0xfe,
            0xba,
            kind @ (0xbe | 0xbf),
            n0,
            n1,
            n2,
            n3,
            ref slices @ ..,
        ] => {
            let stride = if kind == 0xbf { 32 } else { 20 };
            let named = 0..u32::from_be_bytes([n0, n1, n2, n3]);
            let loadable = slices.chunks_exact(stride).zip(named).any(|(slice, _)| {
                matches!(*slice, [c0, c1, c2, c3, ..] if loads([c0, c1, c2, c3], rosetta))
            });
            if loadable { Ok(()) } else { other_cpu() }
        }
        _ => Err(Errno::NOEXEC.into()),
    }
}

/// The ELF machine this host runs, and the 32-bit one its kernel may also take.
const MACHINES: Option<[u16; 2]> = if cfg!(target_arch = "aarch64") {
    Some([183, 40])
} else if cfg!(target_arch = "x86_64") {
    Some([62, 3])
} else {
    None
};

/// `binfmt_elf`'s refusals: the magic, the machine, the type, and the loader a program header
/// names (System V gABI, chapters 4 and 5; both hosts are 64-bit little-endian).
fn elf(file: &File, head: &[u8], workspace: &Path) -> io::Result<()> {
    if !head.starts_with(b"\x7fELF") {
        return Err(Errno::NOEXEC.into());
    }
    let Some([own, narrow]) = MACHINES else {
        return Ok(());
    };
    let machine = u16::from_le_bytes(bytes_at(file, 18)?);
    // A 32-bit image is the kernel's to take or refuse, as it was built.
    if machine == narrow {
        return Ok(());
    }
    let kind = u16::from_le_bytes(bytes_at(file, 16)?);
    if machine != own || !matches!(kind, 2 | 3) {
        return Err(Errno::NOEXEC.into());
    }
    let table = u64::from_le_bytes(bytes_at(file, 32)?);
    for index in 0..u16::from_le_bytes(bytes_at(file, 56)?) {
        let at = table.saturating_add(u64::from(index).saturating_mul(56));
        // PT_INTERP.
        if u32::from_le_bytes(bytes_at(file, at)?) == 3 {
            let offset = u64::from_le_bytes(bytes_at(file, at.saturating_add(8))?);
            let length = u64::from_le_bytes(bytes_at(file, at.saturating_add(32))?);
            return loader(file, offset, length, workspace);
        }
    }
    Ok(())
}

/// `N` bytes of the image at `at`; an image that ends first is one the kernel cannot execute.
fn bytes_at<const N: usize>(file: &File, at: u64) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    match file.read_exact_at(&mut bytes, at) {
        Ok(()) => Ok(bytes),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Err(Errno::NOEXEC.into()),
        Err(error) => Err(error),
    }
}

/// The loader `PT_INTERP` names, which execve(2) opens for execution: a NUL-ended path of at
/// most `PATH_MAX` bytes.
fn loader(file: &File, offset: u64, length: u64, workspace: &Path) -> io::Result<()> {
    let length = match usize::try_from(length) {
        Ok(length @ 2..=4096) => length,
        Ok(_) | Err(_) => return Err(Errno::NOEXEC.into()),
    };
    let mut named = vec![0; length];
    file.read_exact_at(&mut named, offset)?;
    let Some((&0, named)) = named.split_last() else {
        return Err(Errno::NOEXEC.into());
    };
    let under = workspace.join(OsStr::from_bytes(named));
    executable(&under).map_err(|error| standing_on("loader", &under, error))
}

/// Whether a `binfmt_misc` registration takes the file, so the kernel runs it with that
/// registration's interpreter. At most 256 entries of 4 KiB are read; `register` is the
/// registry's write-only door, and a host with no registry has registered nothing. A registry
/// that cannot be read is that error: the spawn is refused either way, naming why.
fn registered(registry: &Path, head: &[u8], path: &Path) -> io::Result<bool> {
    let entries = match std::fs::read_dir(registry) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let registrations = entries
        .take(256)
        .filter(|listed| !matches!(listed, Ok(entry) if entry.file_name() == "register"));
    for entry in registrations {
        let entry = entry?;
        let mut text = String::new();
        File::open(entry.path())?
            .take(4096)
            .read_to_string(&mut text)?;
        if takes(&text, head, path) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The kernel's `binfmt_misc` rule: an enabled registration takes a file by its extension, or by
/// its magic at its offset under its mask, over a 256-byte head padded with zeros.
fn takes(registration: &str, head: &[u8], path: &Path) -> bool {
    let field = |name: &str| {
        registration
            .lines()
            .find_map(|line| line.strip_prefix(name))
    };
    if registration.lines().next() != Some("enabled") {
        return false;
    }
    if let Some(extension) = field("extension .") {
        return path.extension() == Some(OsStr::new(extension));
    }
    let (Some(offset), Some(magic)) = (field("offset "), field("magic ").and_then(hex)) else {
        return false;
    };
    // No mask judges every bit.
    let mask = match field("mask ") {
        Some(text) => hex(text),
        None => Some(vec![0xff; magic.len()]),
    };
    let (Ok(offset), Some(mask)) = (offset.parse::<usize>(), mask) else {
        return false;
    };
    let mut padded = [0_u8; 256];
    for (slot, byte) in padded.iter_mut().zip(head) {
        *slot = *byte;
    }
    let Some(window) = padded.get(offset..offset.saturating_add(magic.len())) else {
        return false;
    };
    window
        .iter()
        .zip(&magic)
        .zip(&mask)
        .all(|((byte, wanted), kept)| (byte ^ wanted) & kept == 0)
}

/// The bytes of a magic or a mask as `binfmt_misc` prints them, two hex digits each.
fn hex(text: &str) -> Option<Vec<u8>> {
    (0..text.len())
        .step_by(2)
        .map(|at| {
            let pair = text.get(at..at.saturating_add(2))?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect()
}

/// Seeded simulations of the `#!` cut and the `binfmt_misc` rule (larry#631).
#[cfg(test)]
#[path = "sim_program.rs"]
mod tests;
