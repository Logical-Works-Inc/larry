//! Seeded simulations of the program lookup's own rules (larry#631): the `#!` cut, the ELF
//! headers, the `binfmt_misc` registration and the Mach-O head, each on every host. Sources:
//! execve(2), the System V gABI, `mach-o/loader.h`, Linux `fs/binfmt_script.c`,
//! `fs/binfmt_elf.c` and `Documentation/admin-guide/binfmt-misc.rst`.

use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use lgwks_std::seeded::Seeded;

use super::{EBADARCH, HEAD_BYTES, elf, interpreter, mach, registered};

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds each sweep runs.
const SEEDS: u64 = 256;

/// The name a `#!` line holds after `blanks`, followed by `rest`, in a head that is `full`.
fn cut(after_mark: &str, full: bool) -> Option<Vec<u8>> {
    interpreter(after_mark.as_bytes(), full)
        .map(<[u8]>::to_vec)
        .ok()
}

/// larry#631: the `#!` line is cut as the kernel cuts it. Blanks come before the name and end
/// it, a NUL ends it, a CR is part of it, and a full head with no newline refuses a name it may
/// have cut (XNU refuses every such head).
#[test]
fn sim_the_interpreter_line_is_cut_as_the_kernel_cuts_it() -> TestResult {
    let mac = cfg!(target_os = "macos");
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let blanks = " \t".repeat(rng.index(3)?);
        let name = format!("/bin/s{}", "h".repeat(rng.index(8)?.saturating_add(1)));
        let end = *[" -e", "\t-e", "\0-e", "", "\n/bin/other"]
            .get(rng.index(5)?)
            .ok_or("an end")?;
        let line = format!("{blanks}{name}{end}");
        let want = Some(name.clone().into_bytes());
        assert_eq!(cut(&line, false), want, "seed {seed}: {line:?}");
        let ended = end.starts_with('\n');
        let may_be_cut = !ended && (mac || end.is_empty());
        let full = if may_be_cut { None } else { want };
        assert_eq!(cut(&line, true), full, "seed {seed}: full {line:?}");
        assert_eq!(
            cut(&format!("{name}\r\n"), false),
            Some(format!("{name}\r").into_bytes()),
            "seed {seed}: a CR is part of the name"
        );
        assert_eq!(
            cut(&format!("{blanks}\n{name}"), false),
            None,
            "seed {seed}: an empty line names nothing"
        );
    }
    assert_eq!(
        HEAD_BYTES,
        if mac { 512 } else { 256 },
        "the head the kernel reads"
    );
    Ok(())
}

/// larry#631: a Mach-O head is judged as XNU judges it. A 64-bit executable of a CPU the host
/// loads runs, `x86_64` on Apple silicon only once Rosetta is there; another CPU, a 32-bit or a
/// byte-swapped image is EBADARCH; a library or no Mach-O at all is ENOEXEC; and a universal head
/// counts only the slices it names.
#[test]
fn sim_a_mach_head_runs_only_for_a_cpu_of_this_host() -> TestResult {
    const X86_64: u32 = 0x0100_0007;
    const ARM64: u32 = 0x0100_000c;
    let arm = cfg!(target_arch = "aarch64");
    let host = if arm { ARM64 } else { X86_64 };
    let noexec = rustix::io::Errno::NOEXEC.raw_os_error();
    let judged =
        |head: &[u8], rosetta: bool| mach(head, rosetta).err().map(|error| error.raw_os_error());
    let refused = |code: i32| Some(Some(code));
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let rosetta = rng.below(2)? == 0;
        let cpu = *[X86_64, ARM64, 0x0100_0012, 7]
            .get(rng.index(4)?)
            .ok_or("a CPU")?;
        let loads = cpu == host || (arm && rosetta && cpu == X86_64);
        let filetype = u32::try_from(rng.below(8)?.saturating_add(1))?;
        let mut thin = [0xfeed_facf, cpu, 0, filetype]
            .map(u32::to_le_bytes)
            .concat();
        let want = match (loads, filetype) {
            (false, _) => refused(EBADARCH),
            (true, 2) => None,
            (true, _) => refused(noexec),
        };
        assert_eq!(judged(&thin, rosetta), want, "seed {seed}: cpu {cpu:#x}");
        thin.truncate(rng.index(12)?.saturating_add(4));
        assert_eq!(
            judged(&thin, rosetta),
            refused(noexec),
            "seed {seed}: a thin head cut short"
        );

        let wide = rng.below(2)? == 0;
        let magic: u32 = if wide { 0xcafe_babf } else { 0xcafe_babe };
        let before = rng.index(4)?;
        let slices = u32::try_from(before.saturating_add(1))?;
        let named = u32::try_from(rng.index(before.saturating_add(2))?)?;
        let mut universal = [magic, named].map(u32::to_be_bytes).concat();
        for slice in 0..slices {
            let mut entry = vec![0_u8; if wide { 32 } else { 20 }];
            let of = if slice.saturating_add(1) == slices {
                cpu
            } else {
                0x0100_0012
            };
            for (at, byte) in entry.iter_mut().zip(of.to_be_bytes()) {
                *at = byte;
            }
            universal.extend_from_slice(&entry);
        }
        let want = if loads && named >= slices {
            None
        } else {
            refused(EBADARCH)
        };
        assert_eq!(
            judged(&universal, rosetta),
            want,
            "seed {seed}: {named} of {slices} slices, the last {cpu:#x}"
        );
    }
    for head in [
        [0xce, 0xfa, 0xed, 0xfe],
        [0xfe, 0xed, 0xfa, 0xce],
        [0xfe, 0xed, 0xfa, 0xcf],
    ] {
        assert_eq!(judged(&head, true), refused(EBADARCH), "{head:x?}");
    }
    assert_eq!(judged(b"\x7fELF", true), refused(noexec), "an ELF image");
    Ok(())
}

/// Writes `value` over `image` from `at`.
fn set(image: &mut [u8], at: usize, value: &[u8]) {
    for (slot, byte) in image.iter_mut().skip(at).zip(value) {
        *slot = *byte;
    }
}

/// larry#631: an ELF image is judged by its headers as `binfmt_elf` judges them: the magic, a
/// machine of this host (the 32-bit one is the kernel's), an executable or shared type, and the
/// loader `PT_INTERP` names, which must be a NUL-ended path to a regular file this user may run.
/// An image cut inside its headers is ENOEXEC.
#[test]
fn sim_an_elf_image_is_judged_by_its_headers() -> TestResult {
    let arm = cfg!(target_arch = "aarch64");
    let (own, narrow): (u16, u16) = if arm { (183, 40) } else { (62, 3) };
    let noexec = Some(rustix::io::Errno::NOEXEC.raw_os_error());
    let room = crate::executor::sim_tree::scratch("larry-elf")?;
    let path = room.join("image");
    let judged = |image: &[u8]| -> io::Result<io::Result<()>> {
        std::fs::write(&path, image)?;
        let head: Vec<u8> = image
            .iter()
            .copied()
            .take(usize::from(HEAD_BYTES))
            .collect();
        Ok(elf(&File::open(&path)?, &head, &room))
    };
    let loaders: [(&[u8], Option<io::ErrorKind>, bool); 5] = [
        (b"/bin/sh\0", None, false),
        (
            b"/larry-no-such-loader\0",
            Some(io::ErrorKind::NotFound),
            false,
        ),
        (b"/tmp\0", Some(io::ErrorKind::PermissionDenied), false),
        (b"/bin/sh", None, true),
        (b"\0", None, true),
    ];
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let machine = *[own, own, own, narrow, 0xfffe]
            .get(rng.index(5)?)
            .ok_or("a machine")?;
        let kind = u16::try_from(rng.below(4)?.saturating_add(1))?;
        let header: u32 = if rng.below(3)? == 0 { 1 } else { 3 };
        let (loader, missing, malformed) = *loaders.get(rng.index(5)?).ok_or("a loader")?;
        let mut image = vec![0_u8; 120];
        set(&mut image, 0, b"\x7fELF\x02\x01\x01");
        set(&mut image, 16, &kind.to_le_bytes());
        set(&mut image, 18, &machine.to_le_bytes());
        set(&mut image, 32, &64_u64.to_le_bytes());
        set(&mut image, 56, &1_u16.to_le_bytes());
        set(&mut image, 64, &header.to_le_bytes());
        set(&mut image, 72, &120_u64.to_le_bytes());
        set(&mut image, 96, &u64::try_from(loader.len())?.to_le_bytes());
        image.extend_from_slice(loader);
        let said = judged(&image)?;
        let case = format!("seed {seed}: machine {machine} kind {kind} header {header} {loader:?}");
        let raw = said.as_ref().err().and_then(io::Error::raw_os_error);
        let runnable = machine == own && matches!(kind, 2 | 3);
        if machine == narrow || (runnable && header != 3) {
            assert!(said.is_ok(), "{case}: {said:?}");
        } else if !runnable || malformed {
            assert_eq!(raw, noexec, "{case}: {said:?}");
        } else {
            let got = said.as_ref().err().map(io::Error::kind);
            assert_eq!(got, missing, "{case}: {said:?}");
        }
        if machine != narrow {
            image.truncate(rng.index(64)?.saturating_add(4));
            let cut = judged(&image)?;
            assert_eq!(
                cut.as_ref().err().and_then(io::Error::raw_os_error),
                noexec,
                "{case}: cut to {} bytes: {cut:?}",
                image.len()
            );
        }
    }
    // A loader that is a regular file this user may not run, as execve answers it.
    let unrunnable = room.join("loader");
    std::fs::write(&unrunnable, b"loader")?;
    std::fs::set_permissions(&unrunnable, std::fs::Permissions::from_mode(0o644))?;
    let mut loader = unrunnable.into_os_string().into_vec();
    loader.push(0);
    let mut image = vec![0_u8; 120];
    set(&mut image, 0, b"\x7fELF\x02\x01\x01");
    set(&mut image, 16, &2_u16.to_le_bytes());
    set(&mut image, 18, &own.to_le_bytes());
    set(&mut image, 32, &64_u64.to_le_bytes());
    set(&mut image, 56, &1_u16.to_le_bytes());
    set(&mut image, 64, &3_u32.to_le_bytes());
    set(&mut image, 72, &120_u64.to_le_bytes());
    set(&mut image, 96, &u64::try_from(loader.len())?.to_le_bytes());
    image.extend_from_slice(&loader);
    assert_eq!(
        judged(&image)?.err().map(|error| error.kind()),
        Some(io::ErrorKind::PermissionDenied),
        "a loader without execute permission"
    );
    // The same loader with the bit set is taken, so the mode alone refused it.
    std::fs::set_permissions(room.join("loader"), std::fs::Permissions::from_mode(0o755))?;
    let runnable = judged(&image)?;
    assert!(
        runnable.is_ok(),
        "the same loader made runnable: {runnable:?}"
    );
    let script = judged(b"exit 0\n")?;
    assert_eq!(
        script.err().and_then(|error| error.raw_os_error()),
        noexec,
        "no ELF magic"
    );
    Ok(())
}

/// `bytes` as `binfmt_misc` prints them.
fn printed(bytes: &[u8]) -> Result<String, std::fmt::Error> {
    use std::fmt::Write as _;

    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}")?;
    }
    Ok(text)
}

/// larry#631: a `binfmt_misc` registration takes a file by its magic at its offset under its
/// mask, or by its extension, only while enabled, so a format the host can run is never refused
/// and one it cannot is.
#[test]
fn sim_a_binfmt_misc_registration_takes_only_its_own_files() -> TestResult {
    let registry = crate::executor::sim_tree::scratch("larry-binfmt")?;
    let entry = registry.join("format");
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let offset = rng.index(4)?;
        let mut magic = Vec::new();
        let mut mask = Vec::new();
        for _ in 0..rng.index(4)?.saturating_add(2) {
            magic.push(u8::try_from(rng.below(255)?.saturating_add(1))?);
            mask.push(if rng.below(2)? == 0 { 0xff } else { 0xf0 });
        }
        // The first byte is judged whole, so a flipped bit there is always seen.
        *mask.first_mut().ok_or("a mask")? = 0xff;
        let mut head = vec![0x5a_u8; offset];
        head.extend(magic.iter().zip(&mask).map(|(byte, kept)| byte & kept));
        let enabled = rng.below(4)? != 0;
        let state = if enabled { "enabled" } else { "disabled" };
        let text = format!(
            "{state}\ninterpreter /usr/bin/other\nflags: F\noffset {offset}\nmagic {}\nmask {}\n",
            printed(&magic)?,
            printed(&mask)?,
        );
        std::fs::write(&entry, &text)?;
        let file = Path::new("tool.bin");
        assert_eq!(
            registered(&registry, &head, file)?,
            enabled,
            "seed {seed}: its own magic under {text:?}"
        );
        let mut other = head.clone();
        *other.get_mut(offset).ok_or("the magic")? ^= 1;
        assert!(
            !registered(&registry, &other, file)?,
            "seed {seed}: another magic under {text:?}"
        );
        // With no mask every bit counts, and the head is zero past its end.
        let whole = format!("{state}\noffset {offset}\nmagic {}00\n", printed(&magic)?);
        std::fs::write(&entry, whole)?;
        let mut exact = vec![0x5a_u8; offset];
        exact.extend_from_slice(&magic);
        assert_eq!(
            registered(&registry, &exact, file)?,
            enabled,
            "seed {seed}: no mask"
        );

        std::fs::write(&entry, format!("{state}\nextension .bin\n"))?;
        assert_eq!(
            registered(&registry, &head, file)?,
            enabled,
            "seed {seed}: its extension"
        );
        assert!(
            !registered(&registry, &head, Path::new("tool.sh"))?,
            "seed {seed}: another extension"
        );
    }
    // The registry's write-only door is never read, and an entry that is no registration is.
    std::fs::create_dir(registry.join("register"))?;
    for broken in [
        "enabled\n",
        "enabled\noffset x\nmagic 00\n",
        "enabled\noffset 0\nmagic 0g\n",
        // A magic that would end past the 256 bytes the kernel reads.
        "enabled\noffset 255\nmagic 0000\n",
    ] {
        std::fs::write(&entry, broken)?;
        assert!(
            !registered(&registry, &[0, 0], Path::new("tool"))?,
            "{broken:?} takes nothing"
        );
    }
    assert!(
        !registered(&registry.join("absent"), &[0], Path::new("tool"))?,
        "no registry registers nothing"
    );
    let unreadable = registered(&entry, &[0], Path::new("tool"));
    assert!(
        unreadable.is_err(),
        "a registry that cannot be listed is refused, not empty: {unreadable:?}"
    );
    Ok(())
}
