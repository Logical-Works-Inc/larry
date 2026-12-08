//! Line-oriented fixture driver, not the requested native AppCUI view.
use lgwks_larry::demo::{Demo, MAX_INPUT};
use lgwks_macros::Error;
use std::io::{self, BufRead, Read, Write};

/// Why the fixture driver stopped; each variant keeps its cause, and the text of each is the
/// line the driver printed before it had a type (larry#872).
#[derive(Debug, Error)]
enum DriverError {
    /// The driver takes no command-line arguments.
    #[error("no arguments supported; enter help on stdin")]
    Arguments,
    /// A command line past `MAX_INPUT` bytes.
    #[error("DEMO command exceeds 4096 bytes")]
    TooLong,
    /// The read bound does not fit a `u64` on this target.
    #[error("{0}")]
    Bound(#[from] std::num::TryFromIntError),
    /// A command line that is not UTF-8.
    #[error("{0}")]
    NotUtf8(#[from] std::str::Utf8Error),
    /// The snapshot could not be serialized.
    #[error("{0}")]
    Snapshot(#[from] lgwks_std::json::Error),
    /// Standard input, output or error failed.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Runs the line-oriented fixture protocol over standard input and output.
fn run() -> Result<(), DriverError> {
    if std::env::args_os().len() != 1 {
        return Err(DriverError::Arguments);
    }
    let mut demo = Demo::default();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::with_capacity(MAX_INPUT + 2);
    writeln!(output, "{}", demo.snapshot()?)?;
    output.flush()?;
    loop {
        line.clear();
        let count = input
            .by_ref()
            .take(u64::try_from(MAX_INPUT.saturating_add(3))?)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.len() > MAX_INPUT {
            return Err(DriverError::TooLong);
        }
        let command = std::str::from_utf8(&line)?;
        match demo.command(command) {
            Ok(false) => break,
            Ok(true) => {}
            Err(error) => diagnose(&error.to_string())?,
        }
        writeln!(output, "{}", demo.snapshot()?)?;
        output.flush()?;
    }
    Ok(())
}

/// Writes one diagnostic line to standard error.
fn diagnose(message: &str) -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    stderr.write_all(message.as_bytes())?;
    stderr.write_all(b"\n")
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if diagnose(&format!("DEMO failed: {error}")).is_err() {
                return std::process::ExitCode::FAILURE;
            }
            std::process::ExitCode::FAILURE
        }
    }
}
