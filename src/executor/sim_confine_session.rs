//! The Linux session of a confined command (larry#386, ADR 0091). Landlock grants no
//! `/dev/tty`, but a command that kept the person's controlling terminal still holds it
//! through anything it inherits. A command in a session of its own has no controlling
//! terminal: setsid(2), setsid(1) and the POSIX definition of a controlling terminal
//! (IEEE Std 1003.1, 11.1.3).
//!
//! A wrapper also answers for the program behind it, so the program is looked up before the
//! wrapper (larry#598): execvp(3) and the PATH rules of IEEE Std 1003.1, 8.3.

use std::ffi::OsStr;
use std::io;
// The executor refuses to build on a target that is not Unix, and so do its simulations.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use lgwks_std::seeded::Seeded;

use super::{
    ConfineError, Platform, SANDBOX_EXEC, SETSID, confined, installed, layout, shell,
    supported_with,
};
use crate::executor::ExecError;
use crate::executor::command::Place;
use crate::executor::rlimit::CommandLimits;
use crate::executor::run::command_for;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds the program-lookup simulation sweeps.
const LOOKUP_SEEDS: u64 = 256;

/// The limits these commands are built under: a tenant's shipped row (larry#499).
const ROW: CommandLimits = CommandLimits::SHIPPED;

/// The directories one lookup seed draws its PATH from.
const LOOKUP_DIRS: [&str; 4] = ["first", "second", "third", "fourth"];

/// What one directory holds under the looked-up name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    /// Nothing of that name.
    Nothing,
    /// A regular file with an execute bit.
    Program,
    /// A regular file with no execute bit.
    Plain,
    /// A directory of that name.
    Directory,
}

/// Puts `held` at `path`.
fn place_held(path: &Path, held: Held) -> io::Result<()> {
    let mode = match held {
        Held::Nothing => return Ok(()),
        Held::Directory => return std::fs::create_dir(path),
        Held::Program => 0o755,
        Held::Plain => 0o644,
    };
    std::fs::write(path, "#!/bin/sh\n")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// The reference answer, execvp(3)'s: the first executable file on the way wins; else a name that
/// is there but cannot run is refused permission, and a name that is nowhere is not found.
fn reference_lookup(way: &[Held]) -> Option<io::ErrorKind> {
    if way.contains(&Held::Program) {
        None
    } else if way.iter().any(|held| *held != Held::Nothing) {
        Some(io::ErrorKind::PermissionDenied)
    } else {
        Some(io::ErrorKind::NotFound)
    }
}

/// The refusal `command_for` gave for `program`, or `None` when it built the command.
fn lookup_answer(
    program: &str,
    workspace: &Path,
    path_env: &str,
) -> Result<Option<io::ErrorKind>, ExecError> {
    let argv = [String::from(program)];
    match command_for(&argv, Place::Open(workspace), path_env, ROW) {
        Ok(_) => Ok(None),
        Err(ExecError::Spawn { argv0, source }) => {
            assert_eq!(
                argv0, program,
                "the refusal names the command's own program"
            );
            Ok(Some(source.kind()))
        }
        Err(other) => Err(other),
    }
}

/// larry#598: a program the command's PATH does not hold is a typed spawn refusal on every host,
/// whether or not `setsid` wraps it, so exit 127 never stands for a command that was not run.
/// For every seed a drawn PATH of absolute, relative, empty and missing entries gets the
/// reference's answer for a bare name, and a relative name with a slash is judged where it points.
#[test]
fn sim_a_program_missing_from_path_is_refused_typed() -> TestResult {
    for seed in 0..LOOKUP_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let root = crate::executor::sim_tree::scratch("larry-lookup")?;
        let mut held = Vec::new();
        for name in LOOKUP_DIRS {
            std::fs::create_dir(root.join(name))?;
            let drawn = match rng.below(6)? {
                0 => Held::Program,
                1 => Held::Plain,
                2 => Held::Directory,
                _ => Held::Nothing,
            };
            place_held(&root.join(name).join("tool"), drawn)?;
            held.push(drawn);
        }
        let mut entries = Vec::new();
        let mut way = Vec::new();
        for _ in 0..rng.index(5)? {
            let at = rng.index(LOOKUP_DIRS.len())?;
            let name = LOOKUP_DIRS.get(at).ok_or("a directory")?;
            way.push(*held.get(at).ok_or("what it holds")?);
            entries.push(match rng.below(2)? {
                0 => root.join(name).to_string_lossy().into_owned(),
                _ => (*name).to_owned(),
            });
        }
        // A missing entry, or one that is a file, is walked past wherever it sits.
        std::fs::write(root.join("a-file"), "")?;
        for passed_by in ["/larry-no-such-directory", "a-file"] {
            if rng.below(2)? == 0 {
                let at = rng.index(entries.len().saturating_add(1))?;
                entries.insert(at, String::from(passed_by));
            }
        }
        // An empty PATH, and an empty entry, name the working directory, which holds no tool.
        let path_env = entries.join(":");
        assert_eq!(
            lookup_answer("tool", &root, &path_env)?,
            reference_lookup(&way),
            "seed {seed}: a bare name on {path_env:?}"
        );
        // POSIX exec: an empty file name names nothing, whatever the PATH holds.
        assert_eq!(
            lookup_answer("", &root, &path_env)?,
            Some(io::ErrorKind::NotFound),
            "seed {seed}: an empty name on {path_env:?}"
        );
        let at = rng.index(LOOKUP_DIRS.len())?;
        let named = format!("{}/tool", LOOKUP_DIRS.get(at).ok_or("a directory")?);
        let there = [*held.get(at).ok_or("what it holds")?];
        assert_eq!(
            lookup_answer(&named, &root, &path_env)?,
            reference_lookup(&there),
            "seed {seed}: {named} is a path, never looked up on PATH"
        );
    }
    Ok(())
}

/// larry#598: the wrapper would report a program the host lacks as an exit code of its own (127
/// from `setpriv`, 71 from `sandbox-exec`), which reads as the command's judgement. A bare or
/// absolute name the host does not hold is refused typed before the wrapper; a relative path names
/// a file of the confined tree, which the model writes, so the wrapper's exit judges it.
#[test]
fn sim_a_confined_program_the_host_lacks_is_refused_typed() -> TestResult {
    let (_root, state, tree, tmp) = layout("lacks", "w")?;
    // A launch runs the host's own wrapper (larry#1032), so only the host's platform launches.
    for platform in [Platform::Linux, Platform::Macos]
        .into_iter()
        .filter(|platform| *platform == Platform::host())
    {
        let confine = confined(platform, &state, &tree, &tmp)?;
        let build = |program: &str| {
            command_for(
                &[String::from(program)],
                Place::Confined(&confine),
                "/usr/bin:/bin",
                ROW,
            )
        };
        for missing in ["larry-no-such-tool", "/larry-no-such-directory/tool"] {
            match build(missing) {
                Err(ExecError::Spawn { argv0, source }) => {
                    assert_eq!(argv0, missing, "{platform:?}: the program is named");
                    assert_eq!(source.kind(), io::ErrorKind::NotFound, "{platform:?}");
                }
                other => {
                    return Err(
                        format!("{platform:?}: {missing} was not refused: {other:?}").into(),
                    );
                }
            }
        }
        for judged_inside in ["./built-by-the-model", "out/tool", "sh", "/bin/sh"] {
            assert!(
                build(judged_inside).is_ok(),
                "{platform:?}: {judged_inside} starts behind the wrapper"
            );
        }
    }
    Ok(())
}

/// The session comes from the wrapper itself, never from what the host happens to have: a
/// host with `setpriv` but no `setsid` is refused typed, and the command is launched through
/// exactly one `setsid`. A second one would find a session leader, fork, and leave the
/// executor waiting on a parent that already exited while the command runs on outside it.
#[test]
fn sim_confine_linux_needs_setsid_and_starts_its_own_session() -> TestResult {
    let hidden = |tool: &str| tool != SETSID;
    assert!(
        matches!(
            supported_with(Platform::Linux, &hidden),
            Err(ConfineError::MissingWrapper { tool: SETSID })
        ),
        "a Linux host with no setsid cannot confine a command"
    );
    assert!(
        supported_with(Platform::Macos, &hidden).is_ok(),
        "macOS denies /dev/tty in its profile and needs no session tool"
    );
    let (_root, state, tree, tmp) = layout("session", "w")?;
    let command = shell("true");
    let linux = confined(Platform::Linux, &state, &tree, &tmp)?;
    assert_eq!(
        linux.wrap(&command).first().map(String::as_str),
        Some(SETSID),
        "the Linux wrapper starts the session before Landlock"
    );
    // A launch runs each wrapper by its installed path (larry#1032), so only the host's launches.
    if Platform::host() == Platform::Linux {
        let setsid = installed(SETSID).ok_or("a Linux host holds a system setsid")?;
        let (built, program) =
            command_for(&command, Place::Confined(&linux), "/usr/bin:/bin", ROW)?;
        assert_eq!(program, setsid, "the session tool is the program");
        // The first nine words are the start gate's own (larry#645) and its six limits
        // (larry#499); the launch follows them.
        let mut launched = built.get_args().skip(9);
        assert_eq!(launched.next(), Some(OsStr::new(&setsid)));
        assert!(
            launched.all(|word| word != OsStr::new(&setsid)),
            "the command runs through exactly one setsid"
        );
    }
    if Platform::host() == Platform::Macos {
        let mac = confined(Platform::Macos, &state, &tree, &tmp)?;
        let wrapper = installed(SANDBOX_EXEC).ok_or("macOS holds sandbox-exec")?;
        let (_, mac_program) = command_for(&command, Place::Confined(&mac), "/usr/bin:/bin", ROW)?;
        assert_eq!(mac_program, wrapper, "macOS runs its own wrapper first");
    }
    Ok(())
}

/// Seeds the kernel-differential sim sweeps.
const IMAGE_SEEDS: u64 = 256;

/// The interpreter path of a script that names none the host has.
const NO_INTERPRETER: &str = "/larry-no-such-interpreter";

/// One program file a seed draws.
#[derive(Clone, Copy, Debug)]
enum Image {
    /// A `#!/bin/sh` script.
    Script,
    /// A script that itself exits 127, which is the command's own exit.
    ExitingScript,
    /// A script whose interpreter is a script.
    NestedScript,
    /// A native binary, through a link.
    Binary,
    /// A script whose interpreter is not there.
    MissingInterpreter,
    /// A script saved with CRLF line ends, so the interpreter's name ends in a CR.
    CarriageReturn,
    /// A `#!` line that names nothing.
    EmptyShebang,
    /// A script with no `#!` line, which libc would hand to `/bin/sh`.
    NoShebang,
    /// Random bytes.
    Random,
    /// A script with no execute bit.
    PlainMode,
    /// A script whose interpreter is a directory.
    DirectoryInterpreter,
    /// A script whose interpreter has no execute bit.
    PlainInterpreter,
    /// A script that names itself.
    SelfInterpreter,
    /// An ELF image for a machine no host is.
    ForeignMachine,
    /// An ELF magic and nothing after it.
    TruncatedElf,
    /// A native ELF image whose loader is not there.
    MissingLoader,
    /// A native ELF object file, which is not an executable.
    RelocatableElf,
    /// A `#!` line whose interpreter runs past the head the kernel reads.
    LongInterpreter,
    /// A `#!` line whose argument runs past that head, the interpreter whole.
    LongArgument,
    /// A native ELF image whose loader is a directory.
    DirectoryLoader,
    /// A thin Mach-O executable for `PowerPC`, which no Mac runs.
    ForeignCpu,
    /// A universal Mach-O whose one slice is for `PowerPC`.
    ForeignSlices,
    /// A universal Mach-O with a slice for this host after one for `PowerPC`.
    MixedSlices,
    /// A thin Mach-O executable header for this host.
    ThinHeader,
    /// A Mach-O dynamic library for this host, which libc would hand to `/bin/sh`.
    Library,
}

/// Every image, for the draw.
const IMAGES: [Image; 25] = [
    Image::DirectoryLoader,
    Image::ForeignCpu,
    Image::ForeignSlices,
    Image::MixedSlices,
    Image::ThinHeader,
    Image::Library,
    Image::Script,
    Image::ExitingScript,
    Image::NestedScript,
    Image::Binary,
    Image::MissingInterpreter,
    Image::CarriageReturn,
    Image::EmptyShebang,
    Image::NoShebang,
    Image::Random,
    Image::PlainMode,
    Image::DirectoryInterpreter,
    Image::PlainInterpreter,
    Image::SelfInterpreter,
    Image::ForeignMachine,
    Image::TruncatedElf,
    Image::MissingLoader,
    Image::RelocatableElf,
    Image::LongInterpreter,
    Image::LongArgument,
];

/// What execve(2) answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// It runs.
    Runs,
    /// ENOENT.
    Missing,
    /// EACCES.
    Denied,
    /// ENOEXEC.
    Format,
    /// ELOOP.
    Loop,
    /// EBADARCH, XNU's answer for an image of another CPU.
    Arch,
}

/// The answer of execve(2) for `image`; XNU takes one interpreter and loads no ELF, and Linux
/// loads no Mach-O.
fn expected(image: Image) -> Verdict {
    let linux = cfg!(target_os = "linux");
    match image {
        Image::Script | Image::ExitingScript | Image::Binary => Verdict::Runs,
        Image::NestedScript | Image::LongArgument if linux => Verdict::Runs,
        Image::MixedSlices | Image::ThinHeader if !linux => Verdict::Runs,
        Image::ForeignCpu | Image::ForeignSlices if !linux => Verdict::Arch,
        Image::SelfInterpreter if linux => Verdict::Loop,
        Image::MissingLoader if linux => Verdict::Missing,
        Image::DirectoryLoader if linux => Verdict::Denied,
        Image::MissingInterpreter | Image::CarriageReturn => Verdict::Missing,
        Image::PlainMode | Image::DirectoryInterpreter | Image::PlainInterpreter => Verdict::Denied,
        Image::NestedScript
        | Image::SelfInterpreter
        | Image::MissingLoader
        | Image::DirectoryLoader
        | Image::ForeignCpu
        | Image::ForeignSlices
        | Image::MixedSlices
        | Image::ThinHeader
        | Image::Library
        | Image::EmptyShebang
        | Image::NoShebang
        | Image::Random
        | Image::ForeignMachine
        | Image::TruncatedElf
        | Image::RelocatableElf
        | Image::LongInterpreter
        | Image::LongArgument => Verdict::Format,
    }
}

/// `EBADARCH` in macOS `sys/errno.h`.
const EBADARCH: i32 = 86;

/// `PowerPC` 64, a CPU type of `mach/machine.h` that no Mac runs.
const POWERPC: u32 = 0x0100_0012;

/// This host's CPU type, as `mach/machine.h` numbers it.
const HOST_CPU: u32 = if cfg!(target_arch = "aarch64") {
    0x0100_000c
} else {
    0x0100_0007
};

/// A 64-bit thin Mach-O header of `filetype` for `cpu` (`mach-o/loader.h`).
fn mach(cpu: u32, filetype: u32) -> Result<Vec<u8>, SimError> {
    let mut image = vec![0_u8; 32];
    put(&mut image, 0, &0xfeed_facf_u32.to_le_bytes())?;
    put(&mut image, 4, &cpu.to_le_bytes())?;
    put(&mut image, 12, &filetype.to_le_bytes())?;
    Ok(image)
}

/// A universal header naming one slice for each of `cpus`, with 32 or 64 bit offsets
/// (`mach-o/fat.h`); every number in it is big-endian.
fn universal(cpus: &[u32], wide: bool) -> Result<Vec<u8>, SimError> {
    let magic: u32 = if wide { 0xcafe_babf } else { 0xcafe_babe };
    let mut image = magic.to_be_bytes().to_vec();
    image.extend_from_slice(&u32::try_from(cpus.len())?.to_be_bytes());
    for cpu in cpus {
        let mut entry = vec![0_u8; if wide { 32 } else { 20 }];
        put(&mut entry, 0, &cpu.to_be_bytes())?;
        image.extend_from_slice(&entry);
    }
    Ok(image)
}

/// Writes `value` into `image` at `at`.
fn put(image: &mut [u8], at: usize, value: &[u8]) -> Result<(), SimError> {
    image
        .get_mut(at..at.saturating_add(value.len()))
        .ok_or(SimError::Missing("room in the image"))?
        .copy_from_slice(value);
    Ok(())
}

/// A 64-bit little-endian ELF executable for `machine` whose one program header names `loader`
/// (System V gABI, chapters 4 and 5).
fn elf(machine: u16, loader: &str) -> Result<Vec<u8>, SimError> {
    let mut image = vec![0_u8; 120];
    let named = u64::try_from(loader.len().saturating_add(1))?;
    put(&mut image, 0, b"\x7fELF\x02\x01\x01")?;
    put(&mut image, 16, &2_u16.to_le_bytes())?;
    put(&mut image, 18, &machine.to_le_bytes())?;
    put(&mut image, 20, &1_u32.to_le_bytes())?;
    put(&mut image, 32, &64_u64.to_le_bytes())?;
    put(&mut image, 52, &64_u16.to_le_bytes())?;
    put(&mut image, 54, &56_u16.to_le_bytes())?;
    put(&mut image, 56, &1_u16.to_le_bytes())?;
    put(&mut image, 64, &3_u32.to_le_bytes())?;
    put(&mut image, 72, &120_u64.to_le_bytes())?;
    put(&mut image, 96, &named.to_le_bytes())?;
    image.extend_from_slice(loader.as_bytes());
    image.push(0);
    Ok(image)
}

/// Writes `body` at `path` with `mode`.
fn write_mode(path: &Path, body: &[u8], mode: u32) -> io::Result<()> {
    std::fs::write(path, body)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Puts `image` at `at`, with what it stands on beside it.
fn plant(image: Image, at: &Path, rng: &mut Seeded) -> Result<(), SimError> {
    let beside = at.with_file_name("beside");
    let native: u16 = if cfg!(target_arch = "aarch64") {
        183
    } else {
        62
    };
    let body: Vec<u8> = match image {
        Image::Script => b"#!/bin/sh\nexit 0\n".to_vec(),
        Image::ExitingScript => b"#! /bin/sh -e\nexit 127\n".to_vec(),
        Image::NestedScript => {
            write_mode(&beside, b"#!/bin/sh\nexit 0\n", 0o755)?;
            format!("#!{}\n", beside.display()).into_bytes()
        }
        Image::Binary => return Ok(std::os::unix::fs::symlink("/bin/sh", at)?),
        Image::MissingInterpreter => format!("#!{NO_INTERPRETER}\n").into_bytes(),
        Image::CarriageReturn => b"#!/bin/sh\r\nexit 0\r\n".to_vec(),
        Image::EmptyShebang => b"#! \t\nexit 0\n".to_vec(),
        Image::NoShebang => b"exit 0\n".to_vec(),
        Image::Random => {
            let mut bytes = vec![0_u8, 1];
            for _ in 0..rng.index(600)? {
                bytes.push(u8::try_from(rng.below(256)?)?);
            }
            bytes
        }
        Image::PlainMode => return Ok(write_mode(at, b"#!/bin/sh\nexit 0\n", 0o644)?),
        Image::DirectoryInterpreter => b"#!/tmp\n".to_vec(),
        Image::PlainInterpreter => {
            write_mode(&beside, b"#!/bin/sh\n", 0o644)?;
            format!("#!{}\n", beside.display()).into_bytes()
        }
        Image::SelfInterpreter => format!("#!{}\n", at.display()).into_bytes(),
        Image::ForeignMachine => elf(0xfffe, NO_INTERPRETER)?,
        Image::TruncatedElf => b"\x7fELF\x02\x01".to_vec(),
        Image::MissingLoader => elf(native, NO_INTERPRETER)?,
        Image::RelocatableElf => {
            let mut object = elf(native, NO_INTERPRETER)?;
            put(&mut object, 16, &1_u16.to_le_bytes())?;
            object
        }
        Image::LongInterpreter => format!("#!/{}\n", "a".repeat(600)).into_bytes(),
        Image::LongArgument => format!("#!/bin/sh -{}\n", "e".repeat(600)).into_bytes(),
        Image::DirectoryLoader => elf(native, "/tmp")?,
        Image::ForeignCpu => mach(POWERPC, 2)?,
        Image::ForeignSlices => universal(&[POWERPC], rng.below(2)? == 0)?,
        Image::MixedSlices => universal(&[POWERPC, HOST_CPU], rng.below(2)? == 0)?,
        Image::ThinHeader => mach(HOST_CPU, 2)?,
        // MH_DYLIB.
        Image::Library => mach(HOST_CPU, 6)?,
    };
    Ok(write_mode(at, &body, 0o755)?)
}

/// The verdict an exec failure carries; any other error is handed back.
fn verdict(error: io::Error) -> Result<Verdict, SimError> {
    let raw = error.raw_os_error();
    if raw == Some(rustix::io::Errno::NOEXEC.raw_os_error()) {
        return Ok(Verdict::Format);
    }
    if raw == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return Ok(Verdict::Loop);
    }
    if cfg!(target_os = "macos") && raw == Some(EBADARCH) {
        return Ok(Verdict::Arch);
    }
    let kind = error.kind();
    if kind == io::ErrorKind::NotFound {
        Ok(Verdict::Missing)
    } else if kind == io::ErrorKind::PermissionDenied {
        Ok(Verdict::Denied)
    } else {
        Err(SimError::Io(error))
    }
}

/// What the spawn owner answers for `program` in `place`.
fn owner_answer(program: &str, place: Place<'_>, path_env: &str) -> Result<Verdict, SimError> {
    match command_for(&[String::from(program)], place, path_env, ROW) {
        Ok(_) => Ok(Verdict::Runs),
        Err(ExecError::Spawn { argv0, source }) => {
            assert_eq!(argv0, program, "the refusal names the command's program");
            verdict(source)
        }
        Err(other) => Err(other.into()),
    }
}

/// What the Linux kernel itself answers: glibc's `posix_spawn` hands `execve`'s errno back and,
/// unlike `execvp`, runs no shell over a file the kernel cannot execute.
fn kernel_answer(path: &Path) -> Result<Verdict, SimError> {
    let spawned = std::process::Command::new(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match spawned {
        Ok(mut child) => {
            child.wait()?;
            Ok(Verdict::Runs)
        }
        Err(error) => verdict(error),
    }
}

/// larry#631: every exec failure of the command is a typed spawn refusal before any wrapper, and
/// the verdict is the kernel's. For every seed one drawn program file, named bare, absolute or
/// relative, in an open or a confined place, gets execve(2)'s answer; on Linux the kernel is
/// asked too. A bare name goes on past a candidate that is missing or refused, as execvp(3) does.
#[test]
fn sim_the_lookup_answers_as_the_kernel_does() -> TestResult {
    for seed in 0..IMAGE_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let (_root, state, tree, tmp) = layout("images", "w")?;
        let first = tree.join("first");
        let later = tree.join("later");
        std::fs::create_dir(&first)?;
        std::fs::create_dir(&later)?;
        let at = rng.index(IMAGES.len())?;
        let image = *IMAGES.get(at).ok_or("an image")?;
        let tool = first.join("tool");
        plant(image, &tool, &mut rng)?;
        let path_env = format!("{}:{}", first.display(), later.display());
        let absolute = tool.to_string_lossy().into_owned();
        // A launch runs the host's own wrapper (larry#1032), so the place is the host's.
        let confine = confined(Platform::host(), &state, &tree, &tmp)?;
        let want = expected(image);

        if cfg!(target_os = "linux") {
            assert_eq!(kernel_answer(&tool)?, want, "seed {seed}: {image:?} kernel");
        }
        for program in [absolute.as_str(), "tool"] {
            for place in [Place::Open(&tree), Place::Confined(&confine)] {
                assert_eq!(
                    owner_answer(program, place, &path_env)?,
                    want,
                    "seed {seed}: {image:?} as {program}"
                );
            }
        }
        assert_eq!(
            owner_answer("first/tool", Place::Open(&tree), &path_env)?,
            want,
            "seed {seed}: {image:?} relative in an open place"
        );
        assert_eq!(
            owner_answer("first/tool", Place::Confined(&confine), &path_env)?,
            Verdict::Runs,
            "seed {seed}: a relative name in the model's tree is the wrapper's to judge"
        );

        write_mode(&later.join("tool"), b"#!/bin/sh\n", 0o755)?;
        let past_it = match want {
            Verdict::Missing | Verdict::Denied => Verdict::Runs,
            Verdict::Runs | Verdict::Format | Verdict::Loop | Verdict::Arch => want,
        };
        assert_eq!(
            owner_answer("tool", Place::Open(&tree), &path_env)?,
            past_it,
            "seed {seed}: {image:?} with a runnable candidate later on the PATH"
        );
    }
    Ok(())
}
