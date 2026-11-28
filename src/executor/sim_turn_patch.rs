//! The turn loop's patch steps (larry#624): what an approved, a stale and a
//! declined patch leave in the report, and what a model that read a key masked
//! can write. Split from `sim_turn.rs` by responsibility; it drives the same
//! real turn against the same scripted gateway.

use super::super::super::session::Approval;
use super::super::super::sim_gateway::{Reply, TestResult};
use super::drive;

/// An approved patch lands every file and is recorded with a receipt for each;
/// one whose digest is stale is refused with its record, and a declined one
/// never runs.
#[test]
fn sim_an_approved_patch_records_a_receipt_per_file() -> TestResult<()> {
    let digest = |text: &str| lgwks_std::hash::blake3(text.as_bytes()).to_hex();
    let (before, after, added) = (digest("alpha\n"), digest("beta\n"), digest("new\n"));
    let patch = lgwks_std::json::json!({"patch": {
        "text": "*** Begin Patch\n*** Update File: a.txt\n@@\n-alpha\n+beta\n*** Add File: b.txt\n+new\n*** End Patch\n",
        "expect_digests": {"a.txt": before.as_str()},
    }})
    .to_string();
    let replies = vec![
        Reply::from(patch.clone()),
        Reply::from(patch.clone()),
        Reply::from(patch),
        Reply::from("{\"done\":\"patched\"}"),
    ];
    let approvals = vec![Approval::Run, Approval::Run, Approval::Decline];
    let (steps, observer, served) = drive("sim-turn-patch", replies, approvals, |work| {
        std::fs::write(work.join("a.txt"), "alpha\n")?;
        Ok(())
    })?;
    assert_eq!(served, 4, "a patch, a stale one, a decline, the summary");
    assert_eq!(observer.passed, vec![true, false], "each patch ends once");
    assert_eq!(
        observer.observations.first(),
        Some(&format!(
            "patched\na.txt {before} -> {after}\nb.txt none -> {added}"
        )),
        "the model is shown the digest its next change names"
    );
    assert_eq!((steps.tally.edits, steps.tally.declined), (2, 1));
    assert!(steps.tally.results.is_empty(), "a patch is not a command");
    assert_eq!(
        steps.tally.changes,
        vec![
            lgwks_std::json::json!({"step": 0, "kind": "patch", "files": [
                {"path": "a.txt", "before_digest": before, "after_digest": after},
                {"path": "b.txt", "before_digest": null, "after_digest": added},
            ]}),
            lgwks_std::json::json!({
                "step": 1, "kind": "patch",
                "refusal": format!("edit file a.txt changed since it was read: its digest is {after}"),
            }),
        ]
    );
    Ok(())
}

/// A model that read a key masked cannot write the mask back: a patch whose
/// context carries the stars matches nothing and writes nothing, and one that
/// changes another line keeps the key's own bytes. No step shows the model the
/// key (ADR 0151, CWE-200). The stub's `LARRY_MODEL_KEY` is `sim-turn`.
#[test]
fn sim_a_patch_after_a_masked_read_keeps_the_key() -> TestResult<()> {
    let digest = |text: &str| lgwks_std::hash::blake3(text.as_bytes()).to_hex();
    let before = "key = sim-turn\nalpha\n";
    let after = "key = sim-turn\nbeta\n";
    let patch = |hunk: &str| {
        Reply::from(
            lgwks_std::json::json!({"patch": {
                "text": format!("*** Begin Patch\n*** Update File: a.txt\n@@\n{hunk}*** End Patch\n"),
                "expect_digests": {"a.txt": digest(before)},
            }})
            .to_string(),
        )
    };
    let replies = vec![
        Reply::from("{\"read\":\"a.txt\"}"),
        patch(" key = ********\n-alpha\n+beta\n"),
        patch("-alpha\n+beta\n"),
        Reply::from("{\"read\":\"a.txt\"}"),
        Reply::from("{\"done\":\"patched\"}"),
    ];
    let approvals = vec![Approval::Run; 4];
    let (steps, observer, served) = drive("sim-turn-masked", replies, approvals, |work| {
        std::fs::write(work.join("a.txt"), before)?;
        Ok(())
    })?;
    assert_eq!(served, 5, "a read, two patches, a read, then the summary");
    assert_eq!(observer.passed, vec![true, false, true, true]);
    let shown = observer.observations.join("\n");
    assert!(shown.contains("key = ********"), "the read is masked");
    assert!(
        !shown.contains("sim-turn"),
        "no step shows the key: {shown}"
    );
    let record = |at: usize, member: &str| {
        steps
            .tally
            .changes
            .get(at)
            .and_then(|record| record.get(member))
            .and_then(lgwks_std::json::Value::as_str)
    };
    assert_eq!(
        record(1, "refusal"),
        Some("patch hunk at line 3 matches nothing in a.txt")
    );
    assert_eq!(
        record(3, "digest"),
        Some(digest(after).as_str()),
        "the file holds the change and the key's own bytes"
    );
    Ok(())
}
