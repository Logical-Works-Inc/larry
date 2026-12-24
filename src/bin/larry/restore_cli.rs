//! `larry restore`: an operator puts a copy of the store back (larry#1052, ADR 0269).

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use lgwks_larry::executor::{process_env, restore_store};

use super::{Refusal, print_line, ran};

/// `larry restore <backup>` swaps the backup in and prints what it restored; any other shape
/// is refused.
pub(super) fn restore_run(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    let [ref backup] = *rest else {
        return Err(Refusal::Unknown);
    };
    ran(
        "",
        process_env()
            .and_then(|read| restore_store(read, Path::new(backup)))
            .and_then(|store| {
                let replaced = store.with_extension("db.replaced");
                print_line(&lgwks_std::json::json!({
                    "restored": store.display().to_string(),
                    "replaced": replaced.is_file().then(|| replaced.display().to_string()),
                }))
            }),
    )
}
