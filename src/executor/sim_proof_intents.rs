//! Seeded simulations of a task's proof commands as effects (larry#770, SD-4).
//!
//! Requirement proved: each "before" measure, journey, "after" measure and mutation run is its
//! own effect; a withdrawal named for one spawns neither it nor any later command and seals no
//! proof; and the journal a kill -9 leaves during one restores with the finished commands
//! completed, the open one unknown and no later one. Several tenants run at once, each over its
//! own state directory. Source: OWASP ASVS 4.0.3 section 4.2.1 and CWE-367.

use std::path::Path;

use lgwks_std::json::{self, Value, json};

use super::model_intents::{SEEDS, cut_at, restored_states, tenants};
use crate::executor::recovery::JOURNALS_DIR;
use crate::executor::sim_gateway::TestResult;
use crate::executor::sim_tree::{Scratch, Shape, origin, path_env, scratch};
use crate::executor::{Settings, Task, execute};

/// What each command writes to the marks file, in the order the task spawns them: two "before"
/// numbers, the acceptance command, two journeys, the two "after" numbers and the mutation run.
const TAGS: [&str; 8] = ["n0", "n1", "c0", "j0", "j1", "n0", "n1", "m"];

/// The effect each command of [`TAGS`] is, as it follows the task id.
const EFFECTS: [&str; 8] = [
    "/proof/before/0",
    "/proof/before/1",
    "/command/0",
    "/proof/journey/0",
    "/proof/journey/1",
    "/proof/after/0",
    "/proof/after/1",
    "/proof/mutants",
];

/// Where the acceptance command stands in [`TAGS`].
const ACCEPTANCE: usize = 2;

/// What one task of one tenant left behind.
struct Ran {
    /// The tenant's state directory, kept until the case ends.
    _state: Scratch,
    /// The folder its repository, marks and journal copy are under.
    root: Scratch,
    /// The settings it ran with.
    settings: Settings,
    /// The sealed report.
    report: Value,
    /// The tag of every command that spawned, in order.
    marks: Vec<String>,
}

/// The argv that appends `tag` to `marks` and prints a number. The command at `cut` also copies
/// the running journal into `image`.
fn argv(
    tag: &str,
    at: usize,
    cut: Option<usize>,
    marks: &Path,
    journals: &Path,
    image: &Path,
) -> Value {
    let mut script = format!("echo {tag} >> \"$0\"; ");
    if cut == Some(at) {
        script.push_str("cp \"$1\"/*.journal \"$2\"/; ");
    }
    script.push_str("echo 1");
    json!([
        "sh",
        "-c",
        script,
        marks.display().to_string(),
        journals.display().to_string(),
        image.display().to_string()
    ])
}

/// Runs the eight-command task of `seed`, open on the host, under the fence action `fence`, with
/// the command at `cut` copying its journal. A number command is the same argv before and after,
/// so it copies only where `cut` names its "before" place or, for an "after" place, its second
/// run, which it tells by the marks already written.
fn run(seed: u64, fence: Option<String>, cut: Option<usize>) -> TestResult<Ran> {
    let (state, root) = (scratch("proof-state")?, scratch("proof-root")?);
    let key = crate::executor::sim_tree::key_file(&state)?
        .display()
        .to_string();
    let table = [
        (
            "LARRY_STATE_DIR",
            Some(state.to_string_lossy().into_owned()),
        ),
        ("PATH", Some(path_env()?)),
        ("LARRY_JOURNAL_KEY_FILE", Some(key)),
        ("LARRY_EXEC_OPEN", Some(String::from("1"))),
        ("LARRY_FENCE_CONTROL", fence),
    ];
    let settings = Settings::from_env(move |name| {
        table
            .iter()
            .find(|entry| entry.0 == name)
            .and_then(|entry| entry.1.clone())
    })?;
    let made = origin(&settings, &root, seed, Shape::Git)?;
    let (marks, image) = (root.join("marks"), root.join("image"));
    std::fs::create_dir_all(&image)?;
    let journals = state.join(JOURNALS_DIR);
    let command = |at: usize| -> TestResult<Value> {
        let tag = TAGS.get(at).ok_or("a tag")?;
        Ok(argv(tag, at, cut, &marks, &journals, &image))
    };
    // A number's first run leaves a flag beside the marks, so its second knows it is "after".
    let number = |before: usize, after: usize| -> TestResult<Value> {
        let tag = TAGS.get(before).ok_or("a tag")?;
        let copying = match cut {
            Some(at) => format!("if [ \"$run\" = {at} ]; then cp \"$1\"/*.journal \"$2\"/; fi; "),
            None => String::new(),
        };
        let script = format!(
            "if [ -e \"$0.{tag}\" ]; then run={after}; else : > \"$0.{tag}\"; run={before}; fi; \
             echo {tag} >> \"$0\"; {copying}echo 1"
        );
        Ok(json!({
            "claim": "speed",
            "name": tag,
            "command": [
                "sh",
                "-c",
                script,
                marks.display().to_string(),
                journals.display().to_string(),
                image.display().to_string()
            ],
        }))
    };
    let document = json!({
        "repo": made.dir.display().to_string(),
        "base": "HEAD",
        "acceptance": [command(ACCEPTANCE)?],
        "proof": {
            "numbers": [number(0, 5)?, number(1, 6)?],
            "journeys": [command(3)?, command(4)?],
            "mutants": {"command": command(7)?, "outcomes": "outcomes.json"},
        },
    });
    let task = Task::parse(&json::to_vec(&document)?)?;
    let report = execute(&task, &settings)?.json().clone();
    let written = match std::fs::read_to_string(&marks) {
        Ok(written) => written,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(cause) => return Err(cause.into()),
    };
    Ok(Ran {
        _state: state,
        root,
        settings,
        report,
        marks: written.lines().map(str::to_owned).collect(),
    })
}

/// The place in [`TAGS`] of a proof command drawn from `drawn`: every one but the acceptance
/// command.
fn proof_place(drawn: u64) -> TestResult<usize> {
    let drawn = usize::try_from(drawn.checked_rem(7).ok_or("a place")?)?;
    Ok(if drawn < ACCEPTANCE {
        drawn
    } else {
        drawn.saturating_add(1)
    })
}

/// The host action that withdraws the proof command at `at`: a "before" measure by its own
/// place, a later one by the commands that run between the diff and it.
fn withdrawal(at: usize) -> String {
    if at < ACCEPTANCE {
        format!("revoke-before:{at}")
    } else {
        format!("revoke-after:{}", at.saturating_sub(ACCEPTANCE))
    }
}

/// A withdrawal named for one proof command spawns the commands before it and nothing of it or
/// after, and the rejected report names the withdrawal and holds no proof.
#[test]
fn sim_a_withdrawal_at_each_proof_command_stops_the_next() -> TestResult {
    for seed in 0..SEEDS {
        tenants(seed, |drawn| {
            let at = proof_place(drawn)?;
            let ran = run(drawn, Some(withdrawal(at)), None)?;
            let report = &ran.report;
            let spawned = TAGS.get(..at).ok_or("the tags before it")?;
            assert_eq!(ran.marks, spawned, "seed {drawn}: {report}");
            assert!(report.get("proof").is_none(), "seed {drawn}: {report}");
            assert_eq!(
                report.get("accepted").and_then(Value::as_bool),
                Some(false),
                "seed {drawn}: {report}"
            );
            let results = report
                .get("results")
                .and_then(Value::as_array)
                .ok_or("results")?;
            assert_eq!(
                results.len(),
                usize::from(at > ACCEPTANCE),
                "seed {drawn}: {report}"
            );
            assert!(
                report
                    .get("denied")
                    .and_then(Value::as_array)
                    .ok_or("denied")?
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|line| line.contains("revoked by name")),
                "seed {drawn}: {report}"
            );
            Ok(())
        })?;
    }
    Ok(())
}

/// The journal a kill -9 leaves while a proof command runs restores with the task's effect and
/// every earlier command completed, the running one unknown (its intent was durable before it
/// spawned) and no later effect at all.
#[test]
fn sim_a_journal_cut_during_a_proof_command_restores_its_finished_commands() -> TestResult {
    for seed in 0..SEEDS {
        tenants(seed, |drawn| {
            let at = proof_place(drawn)?;
            let ran = run(drawn, None, Some(at))?;
            assert_eq!(ran.marks, TAGS, "seed {drawn}: {}", ran.report);
            let mut copies = std::fs::read_dir(ran.root.join("image"))?;
            let path = copies.next().ok_or("the journal was copied")??.path();
            let mut effects = vec![String::new()];
            effects.extend(EFFECTS.iter().map(|effect| (*effect).to_owned()));
            // The task's own effect stands before the first command.
            let wanted = cut_at(at.saturating_add(1), effects.len());
            assert_eq!(
                restored_states(&ran.settings, &ran.root, &path, &effects)?,
                wanted,
                "seed {drawn}: a cut at {at}"
            );
            Ok(())
        })?;
    }
    Ok(())
}
