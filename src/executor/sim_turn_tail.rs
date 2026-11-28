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
/// shapes are cut; the later half print on standard error, where a compiler does.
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
        let command = format!(
            "{{ head -c {filler} /dev/zero | tr '\\000' x; echo; echo '{error}'; }}{to}; exit 1"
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
        let shown = format!(
            "exit status 1 (a stream over 8192 bytes was cut in the middle)\nstdout:\n{out}\nstderr:\n{err}"
        );
        assert_eq!(
            message(&driven.requests, 1, 3)?,
            shown,
            "seed {seed}: the model is shown the head, the count and the tail"
        );
        let steps = driven.steps?;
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
