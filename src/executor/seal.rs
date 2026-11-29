//! What one finished run seals: its results, its diff, its proof and, when the whole-task
//! deadline spent it, the spent deadline beside the results (larry#439, larry#701, larry#711).

use super::Report;
use super::proof::PROOF;
use super::workspace::{Diff, report_members};

/// What one finished run seals: its identity, every result it kept, the change it made, the
/// proof it measured, the brief's records when it has them, and the spent deadline when one
/// ended it.
pub(super) struct SealedRun<'a> {
    /// The run's identity and digest.
    pub(super) task_id: &'a str,
    /// The digest admission checked, recomputed where the report seals it.
    pub(super) task_digest: &'a str,
    /// Every result the run kept, the cut command's with `timed_out: true` when the deadline
    /// spent it.
    pub(super) results: Vec<lgwks_std::json::Value>,
    /// The refusal that stopped the run before its next effect, when the gate refused one.
    pub(super) denied: Option<String>,
    /// What the model wrote, when the task carried a brief.
    pub(super) authored: Option<Vec<lgwks_std::json::Value>>,
    /// The change as it stood after the acceptance commands, or `None` when the tree is gone.
    pub(super) diff: Option<Diff>,
    /// The floor and what the proof commands did; the seal derives the strength from it.
    /// `None` when the run was stopped before them.
    pub(super) proof: Option<lgwks_std::json::Value>,
    /// The spent whole-task deadline, when one ended the run.
    pub(super) deadline_ms: Option<u64>,
    /// Whether the commands ran confined.
    pub(super) confined: bool,
    /// Whether the commands could reach the network.
    pub(super) network: bool,
}

/// Seals `seal` under the tenant's key: the results, the diff, the proof and, when the
/// deadline spent the run, the spent deadline beside the results, so a run that already wrote
/// is accounted for (larry#439). `accepted` derives false whenever the deadline member is
/// present or the proof is under its floor, and `larry verify` re-derives it. The receipt
/// names the key id that sealed it, so a rotated key verifies old receipts by id (larry#211).
pub(super) fn seal_run(seal: SealedRun<'_>, id: i64, key: &lgwks_std::sign::SecretKey) -> Report {
    let mut body = lgwks_std::json::json!({
        "task_id": seal.task_id,
        "task_digest": seal.task_digest,
        "results": seal.results,
        "denied": seal.denied.iter().collect::<Vec<_>>(),
        // Where the commands ran is part of what was run, so an opt-out is on the record
        // (larry#498).
        "confinement": {
            "mode": if seal.confined { "confined" } else { "open" },
            "network": seal.network,
        },
    });
    if let Some(proof) = seal.proof
        && let Some(object) = body.as_object_mut()
    {
        object.insert(String::from(PROOF), proof);
    }
    if let Some(deadline_ms) = seal.deadline_ms
        && let Some(object) = body.as_object_mut()
    {
        object.insert(
            String::from("deadline_passed"),
            lgwks_std::json::json!({"deadline_ms": deadline_ms}),
        );
    }
    // The diff members name whether the diff is the whole change (larry#206).
    if let Some(object) = body.as_object_mut() {
        for (name, member) in report_members(seal.diff) {
            object.insert(name.to_owned(), member);
        }
    }
    // Only a briefed run names what the model wrote, so a plain run's report keeps its shape.
    if let Some(records) = seal.authored
        && let Some(object) = body.as_object_mut()
    {
        object.insert(
            String::from("authored"),
            lgwks_std::json::Value::Array(records),
        );
    }
    Report::sealed(body, key, id)
}
