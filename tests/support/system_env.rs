//! What a `larry` child started with a cleared environment keeps because its system needs it, and
//! not because larry reads it (larry#1091). Windows finds the library behind each socket through
//! `%SystemRoot%`: without it a bind is refused with `WSAEPROVIDERFAILEDINIT`, os error 10106. A
//! Unix system needs nothing.
//!
//! Source: Microsoft, "Windows Sockets Error Codes", 10106. Requirement proved: such a child keeps
//! this one variable on Windows and none elsewhere, so a journey still names all that larry reads.

use std::process::Command;

/// The variables a Windows program cannot do without.
const NEEDED: &[&str] = if cfg!(windows) { &["SystemRoot"] } else { &[] };

/// Hands `command`, whose environment was cleared, what its system needs.
pub(crate) fn keep(command: &mut Command) {
    for name in NEEDED {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

/// A child is handed the needed variables, and no other of this process's.
#[test]
fn a_child_is_handed_what_its_system_needs_and_no_more() {
    let mut child = Command::new("larry");
    keep(&mut child);
    let kept: Vec<_> = child
        .get_envs()
        .filter(|variable| variable.1.is_some())
        .map(|variable| variable.0.to_owned())
        .collect();
    assert_eq!(kept, NEEDED);
}
