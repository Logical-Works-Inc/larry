//! Seeded simulations of the container proof against fake host roots
//! (larry#507). Source: the marker files Docker and Podman write, cgroups(7)'s
//! `0::` line and the cgroup names of the Docker, containerd, CRI-O, Podman and
//! kubelet drivers. Requirement proved: exactly those facts prove a container;
//! a runtime service, a user's own scope, a link, a directory or a short id
//! proves nothing, so the session is confined.

use std::fs;

use lgwks_std::seeded::Seeded;

use super::super::sim_tree::scratch;
use super::{ContainerProof, Platform, container_proof};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), SimError>;

/// Seeds each simulation draws.
const SEEDS: u64 = 64;

/// A 64-digit hex container id drawn from `rng`.
fn id(rng: &mut Seeded) -> Result<String, SimError> {
    let mut parts = Vec::with_capacity(4);
    for _ in 0..4 {
        parts.push(format!("{:016x}", rng.below(u64::MAX)?));
    }
    Ok(parts.concat())
}

/// The proof of a fresh root holding `cgroup` as its `/proc/self/cgroup`.
fn proof_of_cgroup(cgroup: &str) -> Result<Option<ContainerProof>, SimError> {
    let root = scratch("container-cgroup")?;
    let own = root.join("proc").join("self");
    fs::create_dir_all(&own)?;
    fs::write(own.join("cgroup"), cgroup)?;
    Ok(container_proof(Platform::Linux, &root)?)
}

/// Each driver's cgroup name proves a container, whatever the id.
#[test]
fn sim_container_cgroup_names_of_a_container_instance_prove_it() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let id = id(&mut rng)?;
        let paths = [
            format!("/docker/{id}"),
            format!("/system.slice/docker-{id}.scope"),
            format!("/system.slice/containerd.service/cri-containerd-{id}.scope"),
            format!("/machine.slice/libpod-{id}.scope/container"),
            format!("/system.slice/crio-{id}.scope"),
            format!("/kubepods.slice/kubepods-burstable.slice/{id}"),
            format!("/kubepods/besteffort/pod/{id}"),
        ];
        for path in paths {
            assert_eq!(
                proof_of_cgroup(&format!("0::{path}\n"))?,
                Some(ContainerProof::Cgroup),
                "seed {seed}: {path}"
            );
        }
    }
    Ok(())
}

/// A host's own cgroup paths, a user's scope with a container's name, a short or
/// non-hex id and a version 1 line prove nothing.
#[test]
fn sim_container_host_cgroup_paths_prove_nothing() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed.wrapping_add(1 << 32));
        let id = id(&mut rng)?;
        let short: String = id.chars().skip(1).collect();
        let wrong = format!("g{short}");
        let lines = [
            String::from("0::/\n"),
            String::from("0::/init.scope\n"),
            String::from("0::/system.slice/docker.service\n"),
            String::from("0::/system.slice/containerd.service\n"),
            format!("0::/user.slice/user-1000.slice/docker-{id}.scope\n"),
            format!("0::/user.slice/user-1000.slice/kubepods/{id}\n"),
            format!("0::/docker/{short}\n"),
            format!("0::/system.slice/docker-{wrong}.scope\n"),
            format!("0::/system.slice/docker-{id}.service\n"),
            format!("0::/system.slice/{id}\n"),
            format!("0::/docker\n0::/{id}\n"),
            String::from("0::/kubepods\n"),
            format!("12:memory:/docker/{id}\n"),
        ];
        for line in lines {
            assert_eq!(proof_of_cgroup(&line)?, None, "seed {seed}: {line}");
        }
    }
    Ok(())
}

/// Each marker file proves a container; a directory or a link in its place does
/// not, an empty root proves nothing, and a marker that cannot be read is an
/// error, never a proof.
#[test]
fn sim_container_markers_prove_only_as_regular_files() -> TestResult {
    let empty = scratch("container-empty")?;
    assert_eq!(
        container_proof(Platform::Linux, &empty)?,
        None,
        "an empty root"
    );
    let docker = scratch("container-docker")?;
    fs::write(docker.join(".dockerenv"), "")?;
    assert_eq!(
        container_proof(Platform::Linux, &docker)?,
        Some(ContainerProof::DockerEnv)
    );
    let podman = scratch("container-podman")?;
    fs::create_dir_all(podman.join("run"))?;
    fs::write(podman.join("run").join(".containerenv"), "")?;
    assert_eq!(
        container_proof(Platform::Linux, &podman)?,
        Some(ContainerProof::ContainerEnv)
    );
    let shaped = scratch("container-shaped")?;
    fs::create_dir_all(shaped.join(".dockerenv"))?;
    fs::create_dir_all(shaped.join("run"))?;
    fs::write(shaped.join("target"), "")?;
    crate::os_names::symlink(shaped.join("target"), shaped.join("run/.containerenv"))?;
    assert_eq!(
        container_proof(Platform::Linux, &shaped)?,
        None,
        "a directory and a link"
    );
    let broken = scratch("container-broken")?;
    fs::write(broken.join("run"), "")?;
    // Below a file Unix refuses the look, and Windows finds nothing there.
    let refused = |root: &std::path::Path| container_proof(Platform::Linux, root).is_err();
    assert_eq!(
        refused(&broken),
        cfg!(unix),
        "a marker that cannot be read is reported"
    );
    let unread = scratch("container-unread")?;
    fs::write(unread.join("proc"), "")?;
    assert_eq!(refused(&unread), cfg!(unix), "so is the cgroup file");
    assert_eq!(
        [
            ContainerProof::DockerEnv.name(),
            ContainerProof::ContainerEnv.name(),
            ContainerProof::Cgroup.name()
        ],
        ["/.dockerenv", "/run/.containerenv", "the cgroup v2 path"]
    );
    Ok(())
}

/// No fact proves a container on Windows, where any user may have made each of them, and a root
/// that cannot be read is no error there either: nothing is looked at (larry#962).
#[test]
fn sim_container_nothing_proves_one_on_windows() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let root = scratch("container-windows")?;
        match rng.below(3)? {
            0 => fs::write(root.join(".dockerenv"), "")?,
            1 => {
                fs::create_dir_all(root.join("run"))?;
                fs::write(root.join("run").join(".containerenv"), "")?;
            }
            _ => {
                let own = root.join("proc").join("self");
                fs::create_dir_all(&own)?;
                fs::write(
                    own.join("cgroup"),
                    format!("0::/docker/{}\n", id(&mut rng)?),
                )?;
            }
        }
        assert!(
            container_proof(Platform::Linux, &root)?.is_some(),
            "seed {seed}: the same root proves one on Linux"
        );
        assert_eq!(
            container_proof(Platform::Windows, &root)?,
            None,
            "seed {seed}"
        );
    }
    let broken = scratch("container-windows-broken")?;
    fs::write(broken.join("run"), "")?;
    assert_eq!(container_proof(Platform::Windows, &broken)?, None);
    Ok(())
}
