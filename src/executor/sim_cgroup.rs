//! Seeded simulations of the delegation decision and one slice's files over a stand-in tree
//! (larry#499): plain files where the kernel has control files, so a removal that the kernel
//! would allow is refused here and named. Source: cgroup-v2.rst, "Delegation", "No Internal
//! Process Constraint", `memory.events` and `pids.events`. The journey drives the real tree.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::{Admitted, Host, NotDelegated, Slice, count, open, unified};
use crate::executor::rlimit::{CommandLimits, Which};
use crate::executor::sim_tree::{Scratch, scratch};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), SimError>;

/// Seeds the delegation sweep runs.
const SEEDS: u64 = 400;

/// Seeds each slice sweep runs.
const SLICE_SEEDS: u64 = 100;

/// Larry's process id in the stand-in tree.
const PID: u32 = 4_242;

/// Larry's cgroup below the stand-in mount.
const OWN: &str = "/user.slice/larry.scope";

/// The controllers a tree may list; a delegation needs both of the first two.
const CONTROLLERS: [&str; 4] = ["memory", "pids", "cpu", "io"];

/// A stand-in tree: its guard, Larry's cgroup directory and where Larry stands.
fn tree(label: &str) -> Result<(Scratch, PathBuf, Host), SimError> {
    let mount = scratch(label)?;
    let own = mount.join(OWN.trim_start_matches('/'));
    fs::create_dir_all(&own)?;
    let host = Host {
        mount: mount.to_path_buf(),
        own: OWN.to_owned(),
        pid: PID,
    };
    Ok((mount, own, host))
}

/// The control file `file` of `dir`.
fn read(dir: &Path, file: &str) -> io::Result<String> {
    fs::read_to_string(dir.join(file))
}

#[test]
fn sim_a_cgroup_is_used_only_when_it_is_delegated_to_larry_alone() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let (_mount, own, mut host) = tree("larry-cgroup-claim")?;
        let mut listed = Vec::new();
        for controller in CONTROLLERS {
            if rng.below(4)? != 0 {
                listed.push(controller);
            }
        }
        fs::write(own.join("cgroup.controllers"), listed.join(" "))?;
        let others = rng.below(3)? == 0;
        let pgid = i32::try_from(rng.below(30_000)?.saturating_add(10_000))?;
        // The command is spawned before its slice is made, so it is a member too.
        let born_here = rng.below(2)? == 0;
        let mut members = Vec::new();
        if born_here {
            members.push(pgid.to_string());
        }
        if rng.below(2)? == 0 {
            members.push(PID.to_string());
        }
        if others {
            let stranger = u64::from(PID).saturating_add(1);
            members.push(stranger.saturating_add(rng.below(50)?).to_string());
        }
        fs::write(own.join("cgroup.procs"), members.join("\n"))?;
        if rng.below(3)? == 0 {
            fs::create_dir(own.join("larry-host"))?;
        }
        // A second command: Larry already stands in its leaf and claims nothing again.
        let moved = rng.below(4)? == 0;
        if moved {
            fs::create_dir_all(own.join("larry-host"))?;
            host.own = format!("{OWN}/larry-host");
        }
        let limits = CommandLimits::SHIPPED;
        let opened = open(&host, pgid, limits);
        let controlled = listed.contains(&"memory") && listed.contains(&"pids");
        if !moved && !controlled {
            assert!(
                matches!(opened, Err(NotDelegated::NoControllers)),
                "seed {seed}: {opened:?}"
            );
        } else if !moved && others {
            assert!(
                matches!(opened, Err(NotDelegated::Shared)),
                "seed {seed}: {opened:?}"
            );
        } else {
            let slice = opened.map_err(io::Error::other)?;
            let dir = own.join(format!("larry-cmd-{PID}-{pgid}"));
            assert_eq!(slice.dir, dir, "seed {seed}: beside the leaf");
            assert_eq!(read(&own, "cgroup.subtree_control")?, "+memory +pids");
            if !moved {
                // Plain files keep the last write, the held command's; the kernel would
                // hold both.
                let leaf = own.join("larry-host");
                let last = read(&leaf, "cgroup.procs")?;
                assert_eq!(last, pgid.to_string(), "seed {seed}");
            }
            assert_eq!(read(&dir, "cgroup.procs")?, pgid.to_string(), "seed {seed}");
        }
    }
    Ok(())
}

#[test]
fn sim_a_slice_holds_the_rows_memory_and_task_bounds() -> TestResult {
    for seed in 0..SLICE_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let (_mount, own, host) = tree("larry-cgroup-bounds")?;
        fs::write(own.join("cgroup.controllers"), "memory pids")?;
        fs::write(own.join("cgroup.procs"), PID.to_string())?;
        let memory = rng.below(8_000)?.saturating_add(16);
        let tasks = rng.below(5_000)?.saturating_add(4);
        let limits = CommandLimits::SHIPPED
            .with(Which::Memory, memory)
            .and_then(|row| row.with(Which::Tasks, tasks))
            .map_err(crate::executor::ExecError::Limit)?;
        let slice = open(&host, 77, limits).map_err(io::Error::other)?;
        let bytes = memory.saturating_mul(1_048_576).to_string();
        assert_eq!(read(&slice.dir, "memory.max")?, bytes, "seed {seed}");
        // A new stand-in directory holds no swap file, as on a host that accounts none.
        assert!(!slice.dir.join("memory.swap.max").exists(), "seed {seed}");
        assert_eq!(read(&slice.dir, "memory.oom.group")?, "1", "seed {seed}");
        assert_eq!(read(&slice.dir, "pids.max")?, tasks.to_string());
        // The same group's directory is never reused while it stands.
        let again = open(&host, 77, limits);
        assert!(
            matches!(
                again,
                Err(NotDelegated::Refused {
                    file: "the command's cgroup",
                    ..
                })
            ),
            "seed {seed}: {again:?}"
        );
    }
    Ok(())
}

#[test]
fn sim_a_refused_control_file_is_named_and_a_missing_swap_file_is_not() -> TestResult {
    let limits = CommandLimits::SHIPPED;
    let directory = scratch("larry-cgroup-refused")?;
    // A host that accounts swap has the file and gets no swap; one without has no file.
    for (name, swapped) in [("swapped", true), ("unswapped", false)] {
        let dir = directory.join(name);
        fs::create_dir(&dir)?;
        if swapped {
            fs::write(dir.join("memory.swap.max"), "max")?;
        }
        let slice = Slice { dir: dir.clone() };
        slice.fill(9, limits).map_err(io::Error::other)?;
        assert_eq!(read(&dir, "cgroup.procs")?, "9", "{name}");
        let swap = dir.join("memory.swap.max");
        assert_eq!(swap.exists(), swapped, "{name}");
        if swapped {
            assert_eq!(read(&dir, "memory.swap.max")?, "0");
        }
    }
    // A swap file that cannot be looked at (a link to itself) refuses the slice.
    let looped = directory.join("looped");
    fs::create_dir(&looped)?;
    symlink("memory.swap.max", looped.join("memory.swap.max"))?;
    let refused = Slice { dir: looped }.fill(9, limits);
    assert!(
        matches!(
            refused,
            Err(NotDelegated::Refused {
                file: "memory.swap.max",
                ..
            })
        ),
        "{refused:?}"
    );
    for file in [
        "memory.max",
        "memory.swap.max",
        "memory.oom.group",
        "pids.max",
        "cgroup.procs",
    ] {
        let dir = directory.join(format!("refused-{file}"));
        fs::create_dir_all(dir.join(file))?;
        let refused = Slice { dir }.fill(9, limits);
        assert!(
            matches!(refused, Err(NotDelegated::Refused { file: named, .. }) if named == file),
            "{file}: {refused:?}"
        );
    }
    let (_mount, own, host) = tree("larry-cgroup-control")?;
    fs::write(own.join("cgroup.controllers"), "memory pids")?;
    fs::write(own.join("cgroup.procs"), "")?;
    fs::create_dir(own.join("cgroup.subtree_control"))?;
    let refused = open(&host, 9, limits);
    assert!(
        matches!(
            refused,
            Err(NotDelegated::Refused {
                file: "cgroup.subtree_control",
                ..
            })
        ),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn sim_a_closed_slice_names_what_the_kernel_recorded() -> TestResult {
    let limits = CommandLimits::SHIPPED;
    let clock = crate::runtime::live_clock().map_err(crate::executor::ExecError::Gate)?;
    for seed in 0..SLICE_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let directory = scratch("larry-cgroup-close")?;
        let dir = directory.join("slice");
        fs::create_dir(&dir)?;
        let kills = rng.below(3)?;
        let refusals = rng.below(3)?;
        let peak = rng.below(1_000_000)?;
        let accounted = rng.below(5)? != 0;
        if accounted {
            let events = format!("low 0\nmax 7\noom 2\noom_kill {kills}\n");
            fs::write(dir.join("memory.events"), events)?;
            fs::write(dir.join("pids.events"), format!("max {refusals}\n"))?;
            fs::write(dir.join("memory.peak"), format!("{peak}\n"))?;
        }
        let closed = Admitted::In(Slice { dir: dir.clone() }).close(&clock, limits);
        let mut want = Vec::new();
        if accounted && kills > 0 {
            want.push(Which::Memory);
        }
        if accounted && refusals > 0 {
            want.push(Which::Tasks);
        }
        assert_eq!(closed.exceeded, want, "seed {seed}");
        let report = closed.report;
        assert_eq!(report.get("state"), Some(&json!("applied")));
        assert_eq!(
            report.get("memory_mib"),
            Some(&json!(limits.get(Which::Memory)))
        );
        assert_eq!(report.get("tasks"), Some(&json!(limits.get(Which::Tasks))));
        for (member, number) in [
            ("oom_kills", kills),
            ("refused_tasks", refusals),
            ("memory_peak_bytes", peak),
        ] {
            let shown = report.get(member);
            if accounted {
                assert_eq!(shown, Some(&json!(number)), "seed {seed}: {member}");
            } else {
                assert!(
                    shown.and_then(Value::as_str).is_some(),
                    "seed {seed}: {member} says why it is unread"
                );
            }
        }
        // Plain files keep the directory, which the report must say.
        assert!(
            report.get("left").and_then(Value::as_str).is_some(),
            "seed {seed}: {report:?}"
        );
        assert_eq!(read(&dir, "cgroup.kill")?, "1", "seed {seed}");
    }
    Ok(())
}

#[test]
fn sim_a_removed_slice_reports_nothing_left() -> TestResult {
    let limits = CommandLimits::SHIPPED;
    let clock = crate::runtime::live_clock().map_err(crate::executor::ExecError::Gate)?;
    let directory = scratch("larry-cgroup-removed")?;
    let dir = directory.join("slice");
    fs::create_dir(&dir)?;
    // The kernel's control files go with the directory. A stand-in that takes no new file
    // (mode 0500) is as removable; root writes through the mode, so it proves nothing there.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))?;
    if fs::metadata(&dir)?.uid() != 0 {
        let closed = Admitted::In(Slice { dir: dir.clone() }).close(&clock, limits);
        assert_eq!(closed.report.get("left"), Some(&Value::Null));
        assert!(!dir.exists(), "the slice is gone");
        assert_eq!(closed.exceeded, Vec::new());
    }
    Ok(())
}

#[test]
fn sim_a_count_or_listing_that_does_not_parse_is_an_error() -> TestResult {
    let directory = scratch("larry-cgroup-parse")?;
    fs::write(directory.join("events"), "oom 1\noom_kill many\n")?;
    for key in ["oom_kill", "max", ""] {
        let refused = count(&directory, "events", key);
        assert!(
            matches!(&refused, Err(error) if error.kind() == io::ErrorKind::InvalidData),
            "{key:?}: {refused:?}"
        );
    }
    assert_eq!(count(&directory, "events", "oom")?, 1);
    assert_eq!(
        unified("12:pids:/x\n0::/user.slice/a\n").map_err(io::Error::other)?,
        "/user.slice/a"
    );
    let legacy = unified("12:pids:/x\n1:name=systemd:/x\n");
    assert!(
        matches!(legacy, Err(NotDelegated::NoHierarchy(_))),
        "{legacy:?}"
    );
    let limits = CommandLimits::SHIPPED;
    let clock = crate::runtime::live_clock().map_err(crate::executor::ExecError::Gate)?;
    let outside = json!({ "state": "not_delegated", "reason": "shared" });
    let closed = Admitted::Outside(outside.clone()).close(&clock, limits);
    assert_eq!((closed.report, closed.exceeded), (outside, Vec::new()));
    if !cfg!(target_os = "linux") {
        let unsupported = super::admit(9, limits).close(&clock, limits);
        assert_eq!(unsupported.report, json!({ "state": "unsupported" }));
    }
    Ok(())
}
