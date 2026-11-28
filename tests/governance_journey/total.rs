//! The total byte bound of one `larry governance` load (larry#527, ADR 0171), split from
//! `tests/governance_journey.rs` so each file stays one responsibility. Source: CWE-400
//! (uncontrolled resource consumption) and CWE-770 (allocation without limits). Requirement:
//! a document tree past the bound is refused through the shipped binary with one line that
//! names the bound, the documents admitted and their bytes, and no check runs on it.

use std::error::Error;
use std::fs;

use lgwks_std::seeded::Seeded;

use crate::TestResult;
use crate::governed_tree::{DOCUMENTS, Tree, files_under, larry, text};

/// The most bytes one load of the governed documents holds.
const TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// The most bytes one document holds.
const DOCUMENT_BYTES: u64 = 2 * 1024 * 1024;
/// The smallest document the sweep grows, half the bound of one.
const SMALLEST_BYTES: u64 = 1024 * 1024;
/// Seeds the total-bound sweep draws.
const TOTAL_SEEDS: u64 = 8;
/// Where the sweep grows the tree: it sorts after every governed directory, so it loads last.
const GROWN: &str = "docs/zz-grown";

/// How many documents of `tree` are governed, and their bytes together.
fn governed_total(tree: &Tree) -> Result<(u64, u64), Box<dyn Error>> {
    let mut names: Vec<String> = DOCUMENTS.iter().map(|name| String::from(*name)).collect();
    let mut nested = Vec::new();
    files_under(&tree.path, &tree.at("docs"), &mut nested)?;
    names.extend(nested.into_iter().filter(|name| name.ends_with(".md")));
    let mut bytes = 0_u64;
    for name in &names {
        bytes = bytes.saturating_add(fs::metadata(tree.at(name))?.len());
    }
    Ok((u64::try_from(names.len())?, bytes))
}

/// Replaces the grown documents with one sparse file of each of `sizes` and checks the tree:
/// what the checker answered on standard error. A sparse file reads as NUL bytes, which are
/// UTF-8, so the tree grows without writing the bytes.
fn check_grown(tree: &Tree, sizes: &[u64]) -> Result<String, Box<dyn Error>> {
    let grown = tree.at(GROWN);
    if grown.try_exists()? {
        fs::remove_dir_all(&grown)?;
    }
    fs::create_dir_all(&grown)?;
    for (index, size) in sizes.iter().enumerate() {
        fs::File::create(grown.join(format!("part-{index:03}.md")))?.set_len(*size)?;
    }
    let checked = larry(&["governance"], &tree.path)?;
    assert_eq!(checked.status.code(), Some(1), "grown documents never pass");
    Ok(text(&checked.stderr))
}

/// The whole refusal of the grown document `index` after `count` documents of `held` bytes.
fn past_total(index: usize, count: u64, held: u64) -> String {
    format!(
        "FAIL: documents exceed the total byte limit of {TOTAL_BYTES} at {GROWN}/part-{index:03}.md: {count} documents of {held} bytes were admitted before it\n"
    )
}

/// For every seed the first document that would pass the bound is refused alone, naming the
/// bound, the documents admitted before it and their bytes, which never pass the bound; the
/// bound itself is admitted, one byte past it is refused, and a document past its own bound
/// keeps that name.
#[test]
fn sim_load_refuses_aggregate_over_budget() -> TestResult {
    let tree = Tree::governed()?;
    let (count, bytes) = governed_total(&tree)?;
    for seed in 0..TOTAL_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let files = rng.below(8)?.saturating_add(5);
        let mut sizes = Vec::new();
        for _ in 0..files {
            let spread = DOCUMENT_BYTES.saturating_sub(SMALLEST_BYTES);
            sizes.push(SMALLEST_BYTES.saturating_add(rng.below(spread.saturating_add(1))?));
        }
        let (mut admitted, mut held, mut refusal) = (count, bytes, None);
        for (index, size) in sizes.iter().enumerate() {
            if held.saturating_add(*size) > TOTAL_BYTES {
                refusal = Some(past_total(index, admitted, held));
                break;
            }
            admitted = admitted.saturating_add(1);
            held = held.saturating_add(*size);
        }
        assert!(
            held <= TOTAL_BYTES,
            "seed {seed}: the reference holds {held}"
        );
        let said = check_grown(&tree, &sizes)?;
        match refusal {
            Some(wanted) => assert_eq!(said, wanted, "seed {seed}: {sizes:?}"),
            None => assert!(!said.contains("total byte limit"), "seed {seed}: {said}"),
        }
    }

    let mut full = Vec::new();
    let mut room = TOTAL_BYTES.saturating_sub(bytes);
    while room > 0 {
        let size = room.min(DOCUMENT_BYTES);
        full.push(size);
        room = room.saturating_sub(size);
    }
    let said = check_grown(&tree, &full)?;
    assert!(
        !said.contains("byte limit"),
        "the bound is admitted: {said}"
    );
    let filled = count.saturating_add(u64::try_from(full.len())?);
    for one_more in [1, DOCUMENT_BYTES] {
        let mut sizes = full.clone();
        sizes.push(one_more);
        assert_eq!(
            check_grown(&tree, &sizes)?,
            past_total(full.len(), filled, TOTAL_BYTES),
            "{one_more} bytes past a full load"
        );
    }
    let mut oversize = full.clone();
    oversize.push(DOCUMENT_BYTES.saturating_add(1));
    assert_eq!(
        check_grown(&tree, &oversize)?,
        format!(
            "FAIL: document exceeds byte limit: {GROWN}/part-{:03}.md\n",
            full.len()
        ),
        "a document past its own bound is named as that"
    );
    Ok(())
}
