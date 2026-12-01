//! What a session's model sees of a long command stream (larry#512): the first
//! 2 KiB and the last 6 KiB, with one mark naming every byte cut between them.
//! Source: tail(1) and head(1): a compiler or a test run prints its verdict last,
//! so a head-only bound loses the error. Drives the real [`super::Turn`] through
//! the sibling simulations' stub gateway.

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::session::Approval;
use super::super::super::sim_gateway::{Reply, Scripted, TestResult};
use super::{drive_with, message};

/// A command that prints past the capture bound, or well under it, and then its error shows the
/// model that error and the count of the bytes cut, and the report counts the same bytes. Even
/// seeds stay inside the capture's 1 MiB and odd seeds go past it, so both of the capture's
/// shapes are cut; the later half print on standard error, where a compiler does. The first seed
/// exits zero and passes; a long output changes neither the status nor the verdict.
#[test]
fn sim_a_command_printing_a_mebibyte_then_an_error_shows_the_error_to_the_model() -> TestResult<()>
{
    for seed in 0..4_u64 {
        let mut rng = Seeded::from_seed(seed);
        let base = if seed.is_multiple_of(2) {
            20_000
        } else {
            1_048_576
        };
        let filler = usize::try_from(rng.below(4_096)?.saturating_add(base))?;
        let error = format!("error[E{:04}]: the build failed here", rng.below(10_000)?);
        let on_error = seed >= 2;
        let to = if on_error { " >&2" } else { "" };
        let exit = u8::from(seed > 0);
        let command = format!(
            "{{ head -c {filler} /dev/zero | tr '\\000' x; echo; echo '{error}'; }}{to}; exit {exit}"
        );
        let reply = json!({ "command": command }).to_string();
        let driven = drive_with(
            "sim-turn-tail",
            vec![Reply::from(reply), Reply::from("{\"done\":\"read it\"}")],
            Scripted::new(vec![Approval::Run]),
            &[],
            |_| Ok(()),
        )?;
        // The filler, its newline, the error and the error's newline.
        let total = filler.saturating_add(error.len()).saturating_add(2);
        let cut = total.saturating_sub(8_192);
        let tail_filler = 6_144_usize.saturating_sub(error.len().saturating_add(2));
        let stream = format!(
            "{}\n… {cut} bytes cut …\n{}\n{error}\n",
            "x".repeat(2_048),
            "x".repeat(tail_filler),
        );
        let (out, err) = if on_error {
            ("", stream.as_str())
        } else {
            (stream.as_str(), "")
        };
        let shown = format!("stdout:\n{out}\nstderr:\n{err}");
        let said = message(&driven.requests, 1, 3)?;
        let (status, streams) = said.split_once('\n').ok_or("a status line")?;
        assert_eq!(
            streams, shown,
            "seed {seed}: the model is shown the head, the count and the tail"
        );
        // The whole output is kept under its ref for `read_output` (larry#272).
        let cut_status = format!(
            "exit status {exit} (a stream over 8192 bytes was cut in the middle); the whole output, "
        );
        assert!(status.starts_with(&cut_status), "seed {seed}: {status}");
        assert!(
            status.contains(" bytes, is kept as ref "),
            "seed {seed}: {status}"
        );
        assert_eq!(
            driven.observer.passed,
            vec![exit == 0],
            "seed {seed}: only exit zero passes"
        );
        let steps = driven.steps?;
        assert_eq!(steps.tally.interrupted, 0, "seed {seed}: no interrupt");
        let record = steps.tally.results.first().ok_or("the command's record")?;
        let name = if on_error { "stderr" } else { "stdout" };
        assert_eq!(
            record
                .get(format!("{name}_dropped"))
                .and_then(Value::as_u64),
            Some(u64::try_from(cut)?),
            "seed {seed}: the report counts every byte it does not keep"
        );
        assert_eq!(
            record.get(format!("{name}_bytes")).and_then(Value::as_u64),
            Some(u64::try_from(total)?),
            "seed {seed}: the report states the stream's own length"
        );
    }
    Ok(())
}

/// A session shown the error at the end of a long output answers it with a patch, and the patch
/// runs: the cut leaves the session's next step as it was.
#[test]
fn sim_a_patch_after_a_long_failure_runs_with_the_error_shown() -> TestResult<()> {
    let command =
        "head -c 20000 /dev/zero | tr '\\000' x; echo; echo 'error: missing notes.txt'; exit 1";
    let patch = "*** Begin Patch\n*** Add File: notes.txt\n+fixed\n*** End Patch\n";
    let driven = drive_with(
        "sim-turn-tail-patch",
        vec![
            Reply::from(json!({ "command": command }).to_string()),
            Reply::from(json!({ "patch": { "text": patch, "expect_digests": {} } }).to_string()),
            Reply::from("{\"done\":\"patched\"}"),
        ],
        Scripted::new(vec![Approval::Run, Approval::Run]),
        &[],
        |_| Ok(()),
    )?;
    assert!(
        message(&driven.requests, 1, 3)?.contains("\nerror: missing notes.txt\n"),
        "the model is shown the error at the end of the output"
    );
    let steps = driven.steps?;
    assert_eq!(steps.tally.edits, 1, "the patch ran after the long failure");
    Ok(())
}
