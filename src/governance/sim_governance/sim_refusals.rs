//! What the inventory controls themselves refuse, and the one inventory change only the log can
//! catch. Source: CWE-754 (a check that never ran must not read as passed) and GOVERNANCE.md,
//! "What the executable gates check" (inventories "cannot shrink"). Requirement: a control never
//! passes on a text it did not change, and a removed last row is refused by its count.

use lgwks_std::seeded::DrawError;

use super::{crash_line, rewrite_at, row_marker};
use crate::governance::patterns::INVENTORIES;
use crate::governance::sim_support::{
    SimError, SimResult, errors_of, loaded, replace_once, whole_of, with_patterns,
};

/// The helper the re-casing and stripping controls stand on refuses what it cannot rewrite: a
/// span that starts or ends inside a character, runs past the end, overlaps the one before it or
/// runs backwards.
#[test]
fn sim_a_rewrite_off_a_boundary_is_refused() -> SimResult {
    let text = "ab\u{e9}cd";
    let spans: [(&[usize], usize); 5] =
        [(&[3], 1), (&[2], 1), (&[6], 1), (&[0, 1], 2), (&[4, 0], 1)];
    for (offsets, len) in spans {
        let refused = rewrite_at(text, offsets, len, &mut |_| String::new());
        assert!(
            matches!(&refused, Err(SimError::Absent(what)) if what == "a character boundary"),
            "{offsets:?} of {len}: {refused:?}"
        );
    }
    let rewritten = rewrite_at(text, &[0, 4], 2, &mut |found| found.to_ascii_uppercase())?;
    assert_eq!(rewritten, "AB\u{e9}CD", "the rest is kept byte for byte");
    Ok(())
}

/// A log with no planned crash line is refused by name, never read as an empty plan: a longer key
/// and an indented line are not the line.
#[test]
fn sim_a_log_without_its_crash_line_is_refused() {
    let found = crash_line("planned_crash_cases_old: E01\n planned_crash_cases: E01\n");
    assert!(
        matches!(&found, Err(SimError::Absent(what)) if what == "planned_crash_cases"),
        "{found:?}"
    );
}

/// Removing the last row of any inventory leaves its IDs contiguous, so only the count the log
/// repeats can catch it: the refusal names that inventory and the count observed.
#[test]
fn sim_removing_the_last_row_drifts_the_log_count() -> SimResult {
    let base = loaded()?;
    let spec = whole_of(&base, "specification.md")?;
    with_patterns(|patterns| {
        for (inventory, row) in INVENTORIES.iter().zip(&patterns.rows) {
            let ids = patterns.groups(row, &spec, 1);
            let observed = ids.len().saturating_sub(1);
            let last = ids
                .into_iter()
                .max_by_key(|id| (id.len(), *id))
                .ok_or(DrawError::EmptyRange)?;
            let mut documents = base.clone();
            replace_once(
                &mut documents,
                "specification.md",
                &row_marker(inventory.prefix, last),
                &row_marker(inventory.prefix, "removed"),
            )?;
            let errors = errors_of(&documents)?;
            let expected = format!(
                "log inventory drift: {}, observed {observed}",
                inventory.label
            );
            assert!(
                errors.contains(&expected),
                "removing {last}: expected {expected:?} in {errors:?}"
            );
        }
        Ok(())
    })?;
    Ok(())
}
