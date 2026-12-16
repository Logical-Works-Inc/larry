//! `larry-rerank`: ranks JSONL candidates (`{"id": ..., "text": ...}` per line, from
//! `--candidates FILE` or standard input) against `--query` with the pinned local Qwen3 reranker,
//! writes the receipt named by `--receipt` under `tools/receipts/` create-exclusive, and prints it
//! as one JSON line (larry#150, ADR 0013). Built with `--features rerank`. A refusal prints
//! `larry-rerank: <message>` on standard error and exits 1; a usage refusal exits 2.
//!
//! ```text
//! larry-rerank --phase pre-exec|post-exec --query TEXT --receipt tools/receipts/NAME.json
//!              [--candidates FILE] [--top-k N] [--batch-size N] [--max-seconds N]
//! ```

use std::io::{self, Write as _};
use std::process::ExitCode;

use lgwks_larry::rerank::{self, Request, RerankError};

/// Parses the command line, runs the request from the working directory and prints the receipt.
fn rerank_once() -> Result<(), RerankError> {
    let request = Request::parse(std::env::args_os().skip(1))?;
    let root = std::env::current_dir().map_err(RerankError::Io)?;
    let line = rerank::rank(&request, io::stdin().lock(), &root)?;
    let mut out = io::stdout().lock();
    out.write_all(line.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush())
        .map_err(RerankError::Io)
}

/// The exit status of a refusal: 2 when the command line was misused, 1 for any other.
fn exit_code(error: &RerankError) -> u8 {
    let misused = matches!(
        *error,
        RerankError::Usage(_) | RerankError::Argument(_) | RerankError::Number { .. }
    );
    if misused { 2 } else { 1 }
}

fn main() -> ExitCode {
    let Err(error) = rerank_once() else {
        return ExitCode::SUCCESS;
    };
    let code = exit_code(&error);
    // Both arms end FAILURE: the exit does not depend on whether stderr took the line.
    match lgwks_larry::diagnose("larry-rerank", &error.to_string()) {
        Ok(()) => ExitCode::from(code),
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use lgwks_larry::rerank::RerankError;

    use super::exit_code;

    /// Source: the module contract, after POSIX utilities (status 2 for a usage error).
    /// Requirement proved: each misuse of the command line exits 2, and a refusal of the
    /// input or the run exits 1, so a script can tell a typo from a failed rank.
    #[test]
    fn a_misused_command_line_exits_as_usage_and_any_other_refusal_as_failure() {
        let number = "x"
            .parse::<u32>()
            .map(|_| ())
            .map_err(|cause| RerankError::Number {
                flag: String::from("--top-k"),
                text: String::from("x"),
                cause,
            });
        let misuses = [
            RerankError::Usage(String::from("--phase is required")),
            RerankError::Argument(OsString::from("--nope")),
        ];
        for misuse in misuses.iter().chain(number.as_ref().err()) {
            assert_eq!(exit_code(misuse), 2, "{misuse}");
        }
        for refusal in [
            RerankError::Query,
            RerankError::Count,
            RerankError::NotObject,
        ] {
            assert_eq!(exit_code(&refusal), 1, "{refusal}");
        }
    }
}
