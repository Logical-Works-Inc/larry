//! The Seatbelt profile a confined macOS command runs behind (larry#243, ADR 0046): every read
//! beneath the state directory denied but the session's own copy, every write denied but the
//! tree, its scratch directory and one device, and the network denied unless the task holds a
//! grant. Source: Apple's Seatbelt profile language and `lgwks_runtime::rt::process::SandboxProfile`,
//! whose `validate` refuses a profile that confines nothing.

use std::path::PathBuf;

use lgwks_runtime::rt::process::SandboxProfile;

use super::{ConfineError, DEVICE_READS, DEVICE_WRITE, SANDBOX_EXEC, text};

/// `value` as one SBPL string literal's content.
fn quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(character),
        }
    }
    out
}

/// ` (<filter> "<path>")` for each of `paths`.
fn filters(source: &mut String, filter: &str, paths: &[&str]) {
    for path in paths {
        source.push_str(" (");
        source.push_str(filter);
        source.push_str(" \"");
        source.push_str(&quoted(path));
        source.push_str("\")");
    }
}

/// The macOS argv prefix: deny every read beneath `state` but the session's own copy
/// (`workspace`, which holds the tree and the scratch directory), the contents of every file
/// outside `reads` and that copy, every write but beneath the tree and scratch directory and
/// to the one device, and the network unless the task holds a grant.
pub(super) fn prefix(
    state: &str,
    workspace: &str,
    tree: &str,
    scratch: &str,
    reads: &[PathBuf],
    network: bool,
) -> Result<Vec<String>, ConfineError> {
    let mut read_texts = Vec::with_capacity(reads.len());
    for root in reads {
        read_texts.push(text(root)?);
    }
    let own = [workspace, tree, scratch];
    let mut source = String::from("(version 1)(allow default)(deny file-read* (require-all");
    filters(&mut source, "subpath", &[state]);
    source.push_str(" (require-not (require-any");
    filters(&mut source, "subpath", &own);
    source.push_str("))))");
    // Contents only: a name is still resolved and statted, and nothing outside is read.
    source.push_str("(deny file-read-data file-read-xattr (require-not (require-any");
    filters(&mut source, "literal", &["/", DEVICE_WRITE]);
    filters(&mut source, "literal", &DEVICE_READS);
    filters(&mut source, "literal", &["/dev/dtracehelper"]);
    filters(&mut source, "subpath", &["/dev/fd"]);
    filters(&mut source, "subpath", &read_texts);
    filters(&mut source, "subpath", &own);
    source.push_str(")))");
    source.push_str("(deny file-write* (require-not (require-any");
    filters(&mut source, "subpath", &[tree, scratch]);
    filters(&mut source, "literal", &[DEVICE_WRITE]);
    source.push_str(")))");
    // The person's controlling terminal is no route to a command's paint or its keys
    // (larry#323): Linux gives the command a session of its own, and here the profile refuses
    // the device for reading, the write deny above having already left it out.
    source.push_str("(deny file-read* (literal \"/dev/tty\"))");
    // The one kernel interface that returns another process's arguments and
    // environment (`KERN_PROCARGS2`), which `ps e` reads: the executor's holds its
    // model keys (larry#322).
    source.push_str("(deny sysctl-read (sysctl-name \"kern.procargs2\"))");
    // A launch service asks another process to act with the person's authority, and a name
    // lookup is one too, so every one is denied (larry#326).
    source.push_str("(deny mach-lookup)");
    // SBPL gives the last matching rule the decision, so each allow follows its deny.
    if network {
        // A name lookup is a client of the host resolver, so a grant keeps its services and
        // its socket. Every other local socket runs work outside the profile.
        source.push_str(
            "(allow mach-lookup (global-name \"com.apple.mDNSResponder\") \
             (global-name \"com.apple.dnssd.service\"))",
        );
        source.push_str("(deny network-outbound (remote unix-socket))");
        source.push_str(
            "(allow network-outbound (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))",
        );
    } else {
        source.push_str("(deny network*)");
    }
    source.push_str("(deny signal (require-not (require-any (target self) (target pgrp))))");
    source.push_str(
        "(deny process-exec (literal \"/usr/bin/open\") (literal \"/bin/launchctl\") \
         (literal \"/usr/bin/osascript\"))",
    );
    let profile = SandboxProfile::new(source);
    profile.validate().map_err(ConfineError::Invalid)?;
    Ok(vec![
        String::from(SANDBOX_EXEC),
        String::from("-p"),
        String::from(profile.source()),
    ])
}
