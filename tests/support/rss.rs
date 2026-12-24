//! The resident set of a process, read without a spawn where the host allows it (larry#415).
//! Mounted only by the binaries that sample it, so no other binary carries an unused item.

/// The resident set of `pid` in KiB, read from the process's own counters
/// without spawning anything (larry#415): on Linux the kernel's status file
/// already holds `VmRSS` in KiB, and `ps` stays the fallback where there is
/// no `/proc`. A process that is gone, or a status with no `VmRSS` line, is
/// an error, like a `ps` that reports nothing.
///
/// # Errors
///
/// The status file or `ps` cannot be read, or neither names a resident set.
pub(crate) fn rss_kib(pid: &str) -> Result<u64, Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
        for line in status.lines() {
            let mut fields = line.split_whitespace();
            if fields.next() == Some("VmRSS:") {
                let kib: u64 = fields.next().ok_or("no VmRSS value")?.parse()?;
                if fields.next() == Some("kB") {
                    return Ok(kib);
                }
                return Err("VmRSS is not in kB".into());
            }
        }
        Err("no VmRSS line".into())
    }
    #[cfg(windows)]
    {
        let read = crate::ps::sample(pid).map(|(_, rss)| rss);
        Ok(read.ok_or("no resident set")?)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let output = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", pid])
            .output()?;
        Ok(String::from_utf8(output.stdout)?.trim().parse()?)
    }
}

/// Whether the `nth` reading of a loop is taken: each where one costs nothing, and on Windows,
/// where each starts a PowerShell, only every `every`th (larry#1068).
pub(crate) fn due(nth: u64, every: u64) -> bool {
    !cfg!(windows) || nth.is_multiple_of(every)
}
