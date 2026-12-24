//! Whether this process runs inside a container, read from the host, for the
//! one decision that rests on it: `larry acp` runs a model's command on the
//! host only where something outside Larry already isolates it (larry#507).
//!
//! Three facts count. A container runtime or the kernel writes each one and no
//! environment variable sets any: `/.dockerenv` (Docker), `/run/.containerenv`
//! (Podman, podman-run(1)), and a cgroup v2 path (the `0::` line of
//! `/proc/self/cgroup`, cgroups(7)) that names a container instance the way the
//! Docker, containerd, CRI-O, Podman and kubelet cgroup drivers write it. A
//! runtime's own service (`docker.service`) is not a container, and nothing
//! under `user.slice` counts, because a user names their own scopes there.
//! Everything else proves nothing, so the session is confined.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use super::confine::Platform;

/// Most bytes of `/proc/self/cgroup` read: one line per hierarchy.
const CGROUP_BYTES: u64 = 65_536;

/// The length of a container id in a cgroup name, in hex digits.
const ID_DIGITS: usize = 64;

/// The scope prefixes the runtimes' systemd drivers put before a container id.
const SCOPES: [&str; 4] = ["docker-", "cri-containerd-", "crio-", "libpod-"];

/// What proved a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum ContainerProof {
    /// `/.dockerenv`.
    DockerEnv,
    /// `/run/.containerenv`.
    ContainerEnv,
    /// The cgroup v2 path.
    Cgroup,
}

impl ContainerProof {
    /// What a log line names it.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::DockerEnv => "/.dockerenv",
            Self::ContainerEnv => "/run/.containerenv",
            Self::Cgroup => "the cgroup v2 path",
        }
    }
}

/// What proves, beneath the filesystem root `root` (`/` on the real host), that
/// this process is in a container; `None` when nothing does. Nothing does on Windows: the
/// markers are Linux's, so there one is a file anybody may have made (larry#962).
///
/// # Errors
///
/// A marker or the cgroup file exists and could not be read. The caller treats
/// that as no proof.
pub(crate) fn container_proof(
    platform: Platform,
    root: &Path,
) -> io::Result<Option<ContainerProof>> {
    if platform == Platform::Windows {
        return Ok(None);
    }
    if marker(&root.join(".dockerenv"))? {
        return Ok(Some(ContainerProof::DockerEnv));
    }
    if marker(&root.join("run").join(".containerenv"))? {
        return Ok(Some(ContainerProof::ContainerEnv));
    }
    Ok(cgroup(&root.join("proc").join("self").join("cgroup"))?.then_some(ContainerProof::Cgroup))
}

/// Whether `path` is a regular file; a link or a directory in its place is not
/// the marker a runtime writes.
fn marker(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(found.is_file()),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(cause) => Err(cause),
    }
}

/// Whether the cgroup file at `path` places this process in a container.
fn cgroup(path: &Path) -> io::Result<bool> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(cause) => return Err(cause),
    };
    let mut text = String::new();
    file.take(CGROUP_BYTES).read_to_string(&mut text)?;
    Ok(text
        .lines()
        .filter_map(|line| line.strip_prefix("0::"))
        .any(names_a_container))
}

/// Whether a cgroup v2 path names a container instance: `docker/<id>` (the
/// cgroupfs driver), `<runtime>-<id>.scope` (the systemd drivers), or anything
/// beneath the kubelet's `kubepods` tree.
fn names_a_container(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.first() == Some(&"user.slice") {
        return false;
    }
    let nested = parts.windows(2).any(|pair| match *pair {
        [parent, child] => (parent == "docker" && is_id(child)) || parent.starts_with("kubepods"),
        _ => false,
    });
    nested || parts.iter().any(|part| scoped(part))
}

/// Whether `part` is a runtime's scope of one container.
fn scoped(part: &str) -> bool {
    let Some(name) = part.strip_suffix(".scope") else {
        return false;
    };
    SCOPES
        .iter()
        .filter_map(|prefix| name.strip_prefix(prefix))
        .any(is_id)
}

/// Whether `text` is a whole container id.
fn is_id(text: &str) -> bool {
    text.len() == ID_DIGITS && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Seeded simulations of the proof against fake host roots.
#[cfg(test)]
#[path = "sim_container.rs"]
mod sim;
