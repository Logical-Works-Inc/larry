//! The two measurements the executor's performance tests share: a nearest-rank percentile and
//! Linux's high-water resident set size. They lived in `eval::score` until the eval entry point
//! left (larry#903); the tests and the TUI's paint latency still read them.

/// The nearest-rank `percent`ile of `sorted` (ascending): the smallest value at least `percent`
/// percent of the samples do not exceed. `None` for no samples.
pub(crate) fn percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    let rank = percent.saturating_mul(sorted.len()).div_ceil(100).max(1);
    sorted.get(rank.saturating_sub(1)).copied()
}

/// Parses a decimal resident-memory value in KiB with checked arithmetic.
fn parse_rss_kib(text: &str) -> Option<u64> {
    let mut value = 0_u64;
    let mut saw_digit = false;
    for byte in text.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        saw_digit = true;
        value = value
            .checked_mul(10)?
            .checked_add(u64::from(byte.saturating_sub(b'0')))?;
    }
    saw_digit.then_some(value)
}

/// Finds Linux's high-water resident set size in a `/proc/self/status` snapshot.
fn parse_peak_rss_status(status: &str) -> Option<u64> {
    for line in status.lines() {
        let Some(value) = line.strip_prefix("VmHWM:") else {
            continue;
        };
        let value = value.trim().strip_suffix("kB")?.trim();
        return parse_rss_kib(value);
    }
    None
}

/// Reads Linux's high-water resident set size for this process in KiB. Other targets do not
/// expose the same process metric through the standard library.
pub(crate) fn peak_rss_kib() -> Option<u64> {
    let status: Option<String> = {
        #[cfg(target_os = "linux")]
        {
            match std::fs::read_to_string("/proc/self/status") {
                Ok(status) => Some(status),
                Err(_cause) => return None,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    };
    status.as_deref().and_then(parse_peak_rss_status)
}

#[cfg(test)]
mod rss_tests {
    use super::{parse_peak_rss_status, parse_rss_kib};

    #[test]
    fn rss_parser_accepts_a_decimal_digit_and_rejects_malformed_text() {
        assert_eq!(parse_rss_kib("7"), Some(7));
        assert_eq!(parse_rss_kib(""), None);
        assert_eq!(parse_rss_kib("7 kB"), None);
    }

    #[test]
    fn rss_status_scans_past_other_fields_for_high_water_mark() {
        assert_eq!(
            parse_peak_rss_status("Name: larry\nVmPeak: 8 kB\nVmHWM: 42 kB\n"),
            Some(42)
        );
        assert_eq!(parse_peak_rss_status("Name: larry\n"), None);
    }
}
