//! A cut output read back through a whole session (larry#272, ADR 0240): a command
//! whose output passes the cut is answered with the ref of the whole output, and a
//! `read_output` of that ref shows the asked range without asking the person or
//! running the command again; a ref the session never kept is refused by name.
//! Both protocols, the JSON reply and the native tool call, see the same text.
//! Sources: Codex `compact_retained_tool_outputs`, CWE-770 (every bound holds).

#![cfg(test)]

use lgwks_std::json::json;
use lgwks_std::seeded::Seeded;

use super::super::super::super::outputs::reference_of;
use super::super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::super::super::Approval;
use super::super::{HOST_POLICY, member, session_in};
use super::call;

/// A log of 1,000 numbered lines, 30 bytes each: far past the 8 KiB cut, and plain
/// enough that the redactor masks nothing in it.
fn build_log() -> String {
    (0..1_000_u32)
        .map(|line| format!("line {line:05} of the build log\n"))
        .collect()
}

/// For every seed and both protocols, the middle of a cut log comes back byte for
/// byte from its ref, the person is asked only for the command, and an unknown ref
/// is refused with the way forward named.
#[test]
fn sim_outputs_a_cut_log_reads_back_by_its_ref_in_a_session() -> TestResult {
    let log = build_log();
    let whole = format!("stdout:\n{log}\nstderr:\n");
    let reference = reference_of(&whole);
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let offset = usize::try_from(rng.below(20_000)?)?.saturating_add(4_000);
        let length = usize::try_from(rng.below(4_000)?)?.saturating_add(1);
        let read = json!({"ref": reference, "offset": offset, "length": length});
        let stray = json!({"ref": "0000000000000000", "offset": 0, "length": 1});
        let mut seen = Vec::new();
        for native in [false, true] {
            let replies = if native {
                vec![
                    call("shell", &json!({"command": "cat build.log"})),
                    call("read_output", &read),
                    call("read_output", &stray),
                    call("done", &json!({"summary": "read the log"})),
                ]
            } else {
                vec![
                    Reply::from(json!({"command": "cat build.log"}).to_string()),
                    Reply::from(json!({"read_output": read}).to_string()),
                    Reply::from(json!({"read_output": stray}).to_string()),
                    Reply::from(json!({"done": "read the log"}).to_string()),
                ]
            };
            let ran = session_in(
                "sim-outputs-session",
                replies,
                Scripted::new(vec![Approval::Run]),
                HOST_POLICY,
                |work| Ok(std::fs::write(work.join("build.log"), &log)?),
            )?;
            let shown = &ran.observer.observations;
            let cut = shown.first().ok_or("the command was observed")?;
            let named = format!("{} bytes, is kept as ref {reference}", whole.len());
            assert!(cut.contains(&named), "seed {seed}: the ref is named: {cut}");
            let middle = whole
                .get(offset..offset.saturating_add(length))
                .ok_or("the range is in the log")?;
            let range = shown.get(1).ok_or("the read_output was observed")?;
            assert!(
                range.contains(middle),
                "seed {seed}: the range is the log's"
            );
            let refused = shown.get(2).ok_or("the stray ref was observed")?;
            assert!(
                refused.contains("no output is kept under ref 0000000000000000"),
                "seed {seed}: {refused}"
            );
            assert_eq!(
                ran.observer.passed,
                vec![true, true, false],
                "seed {seed}: the person sees the range read and the stray ref refused"
            );
            assert_eq!(member(&ran, "/session/commands")?, &json!(1), "seed {seed}");
            assert_eq!(member(&ran, "/session/reads")?, &json!(2), "seed {seed}");
            assert_eq!(member(&ran, "/session/stop")?, &json!("end_turn"));
            seen.push(shown.clone());
        }
        assert_eq!(
            seen.first(),
            seen.get(1),
            "seed {seed}: one text, both protocols"
        );
    }
    Ok(())
}
