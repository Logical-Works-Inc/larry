//! The read grant of a journey whose command only reads outside its workspace (larry#498).
//! A confined command reads the system directories, the `PATH` directories and its own
//! workspace, so naming the fixture's directory on `PATH` lets the command read the fifo the
//! test controls while it stays confined: process control is proven on the default path.

use std::error::Error;
use std::path::Path;

/// This process's `PATH` with `directory` after it.
pub(crate) fn path_with(directory: &Path) -> Result<String, Box<dyn Error>> {
    Ok(format!(
        "{}:{}",
        std::env::var("PATH")?,
        directory.display()
    ))
}
