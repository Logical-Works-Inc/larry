//! The ship checklist keeps its promise for the first-real-use sweep.
//!
//! Source: `docs/product/SHIP.md` step 3 and ADR 0002: a line is ticked only when its proof ran
//! and printed, so an open line must say what its proof is. larry#372, 2026-11-21: the #321
//! review line read as of 2026-11-19 after ten of its children had merged.
//! Requirement: every open line of the "Sweep #200" section names `Proof:` or `Acceptance:`,
//! and the #321 line names what shipped and what is open, in order, and every ADR since 0092
//! is named on the line of the PR that shipped it (larry#431).

use std::error::Error;
use std::fs;
use std::path::Path;

/// What every test returns.
type TestResult = Result<(), Box<dyn Error>>;

/// The checklist, relative to the repository root.
const SHIP: &str = "docs/product/SHIP.md";
/// The heading word of the sweep section.
const SWEEP: &str = "Sweep #200";
/// More bytes than this in the checklist is refused before it is read.
const MAX_SHIP_BYTES: u64 = 1024 * 1024;

/// The `- ` lines of the section whose `## ` heading contains `title`, up to the next heading.
fn section<'text>(checklist: &'text str, title: &str) -> Vec<&'text str> {
    checklist
        .lines()
        .skip_while(|line| !(line.starts_with("## ") && line.contains(title)))
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with("- "))
        .collect()
}

/// The open lines that name no proof.
fn unproven<'text>(lines: &[&'text str]) -> Vec<&'text str> {
    lines
        .iter()
        .copied()
        .filter(|line| line.starts_with("- [ ]"))
        .filter(|line| !line.contains("Proof:") && !line.contains("Acceptance:"))
        .collect()
}

#[test]
fn the_sweep_section_names_each_open_lines_proof() -> TestResult {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP);
    let bytes = fs::metadata(&path)?.len();
    assert!(bytes <= MAX_SHIP_BYTES, "{SHIP} is {bytes} bytes");
    let checklist = fs::read_to_string(&path)?;
    let lines = section(&checklist, SWEEP);
    let review = lines.iter().find(|line| line.contains("#321"));
    assert!(
        review.is_some_and(|line| line.contains("Shipped") && line.contains("Open in order:")),
        "the #321 line names what shipped and what is open: {review:?}"
    );
    let missing = unproven(&lines);
    assert!(
        missing.is_empty(),
        "each open line names its proof: {missing:?}"
    );
    Ok(())
}

/// One order governs every agent (larry#424): the steps pick the next issue from the work graph
/// #423 and file new work under its epics, so no second order competes with it.
#[test]
fn the_ship_steps_pick_from_the_work_graph() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    let steps: Vec<&str> = checklist
        .lines()
        .skip_while(|line| !line.starts_with("## How a session ships"))
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .collect();
    let first = steps.iter().find(|line| line.starts_with("1. "));
    assert!(
        first.is_some_and(|line| line.contains("#423") && line.contains("-is:blocked")),
        "step 1 picks from the #423 ready query: {first:?}"
    );
    let file = steps.iter().find(|line| line.starts_with("4. "));
    assert!(
        file.is_some_and(|line| line.contains("under its epic in #423")),
        "step 4 files new work under its epic in #423: {file:?}"
    );
    Ok(())
}

/// The first ADR whose shipping PR named it on its checklist line (larry#382, PR #401). Before
/// it, process ADRs shipped with no line of their own.
const FIRST_TICKED_ADR: u32 = 92;
/// More entries than this in `docs/adr` is refused before they are judged.
const MAX_ADRS: usize = 4096;

/// The ADR numbers at or past `FIRST_TICKED_ADR` that no line of `checklist` names as `ADR NNNN`
/// beside the `PR #` that shipped it: a decision named with no PR has not shipped (larry#427).
fn unnamed(checklist: &str, numbers: &[u32]) -> Vec<u32> {
    numbers
        .iter()
        .copied()
        .filter(|&number| number >= FIRST_TICKED_ADR)
        .filter(|number| {
            let name = format!("ADR {number:04}");
            !checklist
                .lines()
                .any(|line| line.contains(&name) && line.contains("PR #"))
        })
        .collect()
}

/// A shipped decision ticks its line (step 3, larry#431): on 2026-11-24 ADRs 0099 to 0103 had
/// merged and the checklist named none of them, so a session read four fixed issues as open.
#[test]
fn every_adr_since_the_ticking_rule_is_named_on_its_line() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let checklist = fs::read_to_string(root.join(SHIP))?;
    let mut numbers = Vec::new();
    for entry in fs::read_dir(root.join("docs/adr"))? {
        assert!(
            numbers.len() < MAX_ADRS,
            "docs/adr holds over {MAX_ADRS} entries"
        );
        let name = entry?.file_name();
        let digits = name.to_str().and_then(|name| name.get(..4));
        if let Some(number) = digits.and_then(|digits| digits.parse::<u32>().ok()) {
            numbers.push(number);
        }
    }
    numbers.sort_unstable();
    assert!(
        numbers.last().is_some_and(|&last| last >= FIRST_TICKED_ADR),
        "docs/adr holds the ticked ADRs: {numbers:?}"
    );
    let missing = unnamed(&checklist, &numbers);
    assert!(
        missing.is_empty(),
        "{SHIP} names no line for ADR {missing:?}: add it to the line of the issue it shipped"
    );
    Ok(())
}

/// The retry pacing decision is ticked with its own pull request (larry#509): the number was
/// written before the pull request existed, and the one predicted belongs to another change.
#[test]
fn the_retry_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0158): PR #666,"),
        "the ADR 0158 entry names PR #666"
    );
    Ok(())
}

/// The closed-effect decision is ticked with its own pull request (larry#809): its first
/// number, 0221, went to larry#772, which merged first.
#[test]
fn the_closed_effect_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0224): PR #819,"),
        "the ADR 0224 entry names PR #819"
    );
    Ok(())
}

/// The one-connection decision is ticked with its own pull request (larry#692): the number
/// predicted before the pull request existed went to another change.
#[test]
fn the_connection_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0172): PR #699,"),
        "the ADR 0172 entry names PR #699"
    );
    Ok(())
}

/// The load-total decision is ticked with its own pull request (larry#527): its first number
/// went to another change that merged before it, and two decisions never share a number.
#[test]
fn the_load_total_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0178): PR #693,"),
        "the ADR 0178 entry names PR #693"
    );
    Ok(())
}

/// The no-scope decision is ticked with its own pull request (larry#476): its number was
/// taken only after `main` and every open pull request were read.
#[test]
fn the_no_scope_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0175): PR #702,"),
        "the ADR 0175 entry names PR #702"
    );
    Ok(())
}

/// The confinement decision is ticked with its own pull request (larry#498): its number was
/// taken past the ones open pull requests already held.
#[test]
fn the_confinement_default_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0182): PR #723,"),
        "the ADR 0182 entry names PR #723"
    );
    Ok(())
}

/// The decode decision is ticked with its own pull request (larry#478).
#[test]
fn the_decode_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0177): PR #718,"),
        "the ADR 0177 entry names PR #718"
    );
    Ok(())
}

/// The floor decision is named with its own pull request (larry#711): its line holds three
/// parts' pull requests, so the check above passes it beside another part's number.
#[test]
fn the_floor_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0215): PR #725,"),
        "the ADR 0215 entry names PR #725"
    );
    Ok(())
}

/// The receipt seed decision is ticked with its own pull request (larry#501): the number
/// predicted before the pull request existed went to another change.
#[test]
fn the_receipt_seed_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0198): PR #777,"),
        "the ADR 0198 entry names PR #777"
    );
    Ok(())
}

/// The `/init` decision is ticked with its own pull request (larry#704): its first number
/// went to another change that merged before it, and two decisions never share a number.
#[test]
fn the_init_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0180): PR #707,"),
        "the ADR 0180 entry names PR #707"
    );
    Ok(())
}

/// The `/init` manifest commands are ticked with their own pull request (larry#705).
#[test]
fn the_init_commands_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(larry#705, ADR 0180): PR #717,"),
        "the larry#705 entry names PR #717"
    );
    Ok(())
}

/// The TLS decision is ticked with its own pull request (larry#505).
#[test]
fn the_tls_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0192): PR #762,"),
        "the ADR 0192 entry names PR #762"
    );
    Ok(())
}

/// The principal proof decision is ticked with its own pull request (larry#488): its
/// number was taken past the ones open pull requests already held.
#[test]
fn the_principal_proof_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0206): PR #788,"),
        "the ADR 0206 entry names PR #788"
    );
    Ok(())
}

/// The codebook split is ticked with its own pull request (larry#763): its first number went
/// to another change that merged before it, and two decisions never share a number.
#[test]
fn the_codebook_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0205): PR #773,"),
        "the ADR 0205 entry names PR #773"
    );
    Ok(())
}

/// The owner-only state tree is ticked with its own pull request (larry#782): 0210 and 0211
/// were held by open pull requests, and two decisions never share a number.
#[test]
fn the_state_tree_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0212): PR #802,"),
        "the ADR 0212 entry names PR #802"
    );
    Ok(())
}

/// The tracker drift decision is ticked with its own pull request (larry#520): 0217 to 0222
/// were held by `main` and open pull requests, and two decisions never share a number.
#[test]
fn the_drift_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0223): PR #822,"),
        "the ADR 0223 entry names PR #822"
    );
    Ok(())
}

/// The withdrawal decision is ticked with its own pull request (larry#772): 0219 and 0220
/// were held by open pull requests, and two decisions never share a number.
#[test]
fn the_withdraw_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0221): PR #821,"),
        "the ADR 0221 entry names PR #821"
    );
    Ok(())
}

/// The serve count decision is ticked with its own pull request (larry#504): 0228 to 0230 were
/// held by `main` and open pull requests, and two decisions never share a number.
#[test]
fn the_serve_count_line_names_the_pull_request_that_shipped_it() -> TestResult {
    let checklist = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SHIP))?;
    assert!(
        checklist.contains("(ADR 0231): PR #845,"),
        "the ADR 0231 entry names PR #845"
    );
    Ok(())
}

#[test]
fn an_adr_past_the_floor_with_no_line_is_named_and_an_older_one_is_not() {
    let sample = "- [x] #1 a fix (ADR 0092): PR #2. #3 another (ADR 0094).";
    assert_eq!(unnamed(sample, &[5, 91, 92, 93, 94, 120]), [93, 120]);
    assert!(unnamed(sample, &[92, 94]).is_empty(), "named ADRs pass");
    assert_eq!(
        unnamed("ADR 93 without padding", &[93]),
        [93],
        "the number is four digits"
    );
    assert_eq!(
        unnamed(
            "- [ ] #4 planned (ADR 0095), no PR yet\n- [x] #5 PR #6",
            &[95]
        ),
        [95],
        "an ADR named on a line with no PR has not shipped"
    );
}

#[test]
fn an_open_line_with_no_proof_is_named_and_a_ticked_one_is_not() {
    let sample = "## 7. Sweep #200\n- [x] #1 done\n- [ ] #2 Proof: a run\n- [ ] #3 bare\n\
                  - [ ] #4 Acceptance: a run\n## 8. Next\n- [ ] #5 bare\n";
    let lines = section(sample, SWEEP);
    assert_eq!(
        lines.len(),
        4,
        "the section stops at the next heading: {lines:?}"
    );
    assert_eq!(unproven(&lines), ["- [ ] #3 bare"]);
    assert!(
        section(sample, "Missing").is_empty(),
        "no section, no lines"
    );
}
