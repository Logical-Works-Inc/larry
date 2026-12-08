//! Boundary tests for the tenant-name rule (larry#484, ADR 0258).
//!
//! Source: RFC 9110 section 15.5.1 (a malformed name is refused before any store is
//! touched) and CWE-639 (a name the edge would refuse must never reach the store).
//! Requirement proved: `is_tenant` refuses empty, overlong and mixed-validity names
//! and keeps fully valid ones, so neither changed line admits what the edge refuses.

use super::{MAX_TENANT_BYTES, is_tenant};

/// The length bound and the per-byte rule both hold: a name passes only when it is
/// 1..=64 bytes and every byte is a letter, digit, `_` or `-`.
#[test]
fn tenant_names_are_checked_by_length_and_by_every_byte() {
    assert!(is_tenant("acme"));
    assert!(is_tenant("a_b-c9"));
    assert!(is_tenant(&"a".repeat(MAX_TENANT_BYTES)));
    assert!(!is_tenant(""));
    assert!(!is_tenant(&"a".repeat(MAX_TENANT_BYTES + 1)));
    assert!(!is_tenant("!"));
    assert!(!is_tenant("a!"));
    assert!(!is_tenant("!a"));
    assert!(!is_tenant("acme corp"));
}
