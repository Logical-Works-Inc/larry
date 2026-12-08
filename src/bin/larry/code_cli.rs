//! `larry code`: runs one program from standard input in the code mode sandbox (larry#828, ADR
//! 0232) and prints what it did as one JSON line. This door offers no tool, so each `tools` call
//! is refused; a session's own tools reach the sandbox through the gate (larry#825).

use std::ffi::OsString;
use std::num::ParseIntError;
use std::process::ExitCode;
use std::string::FromUtf8Error;

use lgwks_larry::executor::ExecError;
use lgwks_larry::executor::code::{
    Bounds, CodeEnd, CodeError, CodeRun, CodeTools, ToolRefused, run_code,
};
use lgwks_macros::Error;
use lgwks_std::json::Value;

use super::{Refusal, failed, print_line, read_stdin, verdict_status};

/// Program bytes read: one past the sandbox's own bound, so a longer program reaches its typed
/// `code_bound` event.
const PROGRAM_LIMIT: u64 = 65_537;

/// The tools of this door: none.
struct NoTools;

impl CodeTools for NoTools {
    fn call(&mut self, _name: &str, _arguments: &Value) -> Result<Value, ToolRefused> {
        Err(ToolRefused::new(
            "unavailable",
            "larry code offers no tools",
        ))
    }
}

/// Why `larry code` ran no program.
#[derive(Debug, Error)]
enum CodeDoor {
    /// `--seed` was not a whole number.
    #[error("code: --seed takes a whole number: {0}")]
    Seed(#[source] ParseIntError),
    /// Standard input could not be read.
    #[error("code: {0}")]
    Input(#[source] ExecError),
    /// The program was not UTF-8 text.
    #[error("code: the program is not UTF-8 text: {0}")]
    Text(#[source] FromUtf8Error),
    /// The host's clock reads before the Unix epoch, so no wall bound can be timed.
    #[error("code clock: {0}")]
    Clock(#[source] lgwks_larry::runtime::error::RuntimeError),
    /// The sandbox could not start.
    #[error("code: {0}")]
    Sandbox(#[source] CodeError),
    /// The report could not be written.
    #[error("code: {0}")]
    Output(#[source] ExecError),
}

/// Whether the program ran to its end and returned a value.
fn returned(run: &CodeRun) -> bool {
    matches!(*run.end(), CodeEnd::Returned(_))
}

/// Runs the program on standard input under `seed` and prints its report. Whether it returned.
fn code_once(seed: u64) -> Result<bool, CodeDoor> {
    let bytes = read_stdin(PROGRAM_LIMIT).map_err(CodeDoor::Input)?;
    let program = String::from_utf8(bytes).map_err(CodeDoor::Text)?;
    let clock = lgwks_larry::runtime::live_clock().map_err(CodeDoor::Clock)?;
    let run = run_code(
        &program,
        seed,
        &Bounds::default(),
        &mut || clock.now(),
        &mut NoTools,
    )
    .map_err(CodeDoor::Sandbox)?;
    print_line(&run.to_json()).map_err(CodeDoor::Output)?;
    Ok(returned(&run))
}

/// The seed the arguments of `code` name: 0 with none.
fn seed_of(rest: &[OsString]) -> Result<u64, Refusal> {
    match *rest {
        [] => Ok(0),
        [ref flag, ref value] if flag == "--seed" => value
            .to_string_lossy()
            .parse::<u64>()
            .map_err(CodeDoor::Seed)
            .map_err(failed("")),
        _ => Err(Refusal::Unknown),
    }
}

/// `larry code [--seed N]`: exit 0 when the program returned, 2 when it threw or was stopped at a
/// bound, 1 when nothing ran. The seed, 0 unless given, sets its clock and randomness.
pub(crate) fn code_run(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    code_once(seed_of(rest)?)
        .map(verdict_status)
        .map_err(failed(""))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{Refusal, seed_of};

    #[test]
    fn a_seed_is_taken_only_by_its_flag_and_a_number() {
        let line = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(matches!(seed_of(&line(&[])), Ok(0)), "no flag is seed zero");
        assert!(
            matches!(seed_of(&line(&["--seed", "7"])), Ok(7)),
            "the flag"
        );
        assert!(
            matches!(seed_of(&line(&["--sed", "7"])), Err(Refusal::Unknown)),
            "another flag takes no seed"
        );
        assert!(
            matches!(seed_of(&line(&["7"])), Err(Refusal::Unknown)),
            "a bare number takes no seed"
        );
        assert!(
            seed_of(&line(&["--seed", "seven"])).is_err(),
            "a word is no seed"
        );
    }
}
