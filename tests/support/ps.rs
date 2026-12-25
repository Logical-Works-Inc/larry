//! The probe's own resident-set sample (larry#269): `ps` reads one live process's CPU seconds and
//! resident set size, so an integration test measures its child without `/usr/bin/time`, without a
//! new crate and without the `unsafe` call `getrusage` would need. The PTY probe in
//! `tests/e2e_journey.rs` and the governance check in `tests/governance_journey.rs` both read it.
//! On Windows `tasklist` reads the resident set; no test there reads CPU seconds.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long the program asked may take to answer.
const WITHIN: Duration = Duration::from_secs(30);

/// CPU seconds and resident set size in KiB of `pid`, from `ps -p <pid> -o time=,rss=`. `None`
/// says the process has gone. A `ps` that gave no reading is an error and no such proof.
#[cfg(not(windows))]
pub(crate) fn sample(pid: &str) -> Result<Option<(f64, u64)>, String> {
    let mut ps = Command::new("ps");
    ps.args(["-p", pid, "-o", "time=,rss="])
        .stdin(Stdio::null());
    answer(&mut ps, WITHIN)?.map_or(Ok(None), |text| read(&text).map(Some))
}

/// The resident set size of `pid` in KiB, `None` once the process has gone.
#[cfg(not(windows))]
pub(crate) fn resident(pid: &str) -> Result<Option<u64>, String> {
    Ok(sample(pid)?.map(|(_, rss)| rss))
}

/// The resident set size of `pid` in KiB, `None` once the process has gone. `tasklist` is in every
/// Windows and starts no shell: PowerShell gave no answer in 30 s on a busy runner (larry#1068).
#[cfg(windows)]
pub(crate) fn resident(pid: &str) -> Result<Option<u64>, String> {
    let mut list = Command::new("tasklist");
    list.args(["/fi", &format!("pid eq {pid}"), "/fo", "csv", "/nh"])
        .stdin(Stdio::null());
    let row = answer(&mut list, WITHIN)?.ok_or("tasklist failed")?;
    listed(&row, pid)
}

/// The KiB in `row`, what `tasklist` prints of `pid`: five quoted fields, the process number second
/// and the size last, grouped as the language of the system has it. Any other text is its notice,
/// in that language, that no process has this number.
fn listed(row: &str, pid: &str) -> Result<Option<u64>, String> {
    let Some(row) = row.trim().strip_prefix('"') else {
        return Ok(None);
    };
    let fields: Vec<&str> = row.trim_end_matches('"').split("\",\"").collect();
    let digits: String = fields
        .last()
        .filter(|_| fields.len() == 5 && fields.get(1) == Some(&pid))
        .into_iter()
        .flat_map(|size| size.chars().filter(char::is_ascii_digit))
        .collect();
    digits
        .parse()
        .map(Some)
        .map_err(|cause| format!("no size of process {pid} in {row:?}: {cause}"))
}

/// CPU seconds and KiB from a line of both, the time in parts at `:`.
fn read(text: &str) -> Result<(f64, u64), String> {
    let unread = || format!("no reading of a process: {text:?}");
    let mut fields = text.split_whitespace();
    let time = fields.next().ok_or_else(unread)?;
    let rss = fields.next().and_then(|field| field.parse().ok());
    let mut seconds = 0.0_f64;
    for part in time.split(':') {
        let part: f64 = part.parse().map_err(|_named| unread())?;
        seconds = seconds.mul_add(60.0, part);
    }
    Ok((seconds, rss.ok_or_else(unread)?))
}

/// What `command` prints, `None` when it ends with a failure. One that has not ended
/// `within` its time is an error: it is killed and not waited for, so nothing it does, a kill that
/// fails included, holds the test. Its few lines wait in the
/// pipe until it has ended.
fn answer(command: &mut Command, within: Duration) -> Result<Option<String>, String> {
    let named = command.get_program().to_string_lossy().into_owned();
    let failed = |cause: std::io::Error| format!("{named}: {cause}");
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(failed)?;
    let asked = Instant::now();
    let ended = loop {
        if let Some(ended) = child.try_wait().map_err(failed)? {
            break ended;
        }
        if asked.elapsed() >= within {
            let killed = child.kill();
            return Err(format!(
                "{named} gave no answer in {within:?}; the kill: {killed:?}"
            ));
        }
        std::thread::park_timeout(Duration::from_millis(5));
    };
    if !ended.success() {
        return Ok(None);
    }
    let mut text = Vec::new();
    let mut printed = child.stdout.take().ok_or("no pipe to read")?;
    printed.read_to_end(&mut text).map_err(failed)?;
    Ok(Some(String::from_utf8_lossy(&text).into_owned()))
}

/// The sampler reads the process it runs in: a live pid has a resident set.
#[test]
fn a_sample_names_the_calling_process() -> Result<(), Box<dyn std::error::Error>> {
    let pid = std::process::id().to_string();
    let rss = resident(&pid)?.ok_or("this test process is said to be gone")?;
    assert!(rss > 0, "ps reported no rss: {rss}");
    Ok(())
}

/// No answer is an error, never "the process has gone", and comes in its time: `sort` waits for
/// the end of an input that this test holds open.
#[test]
fn a_program_that_never_answers_is_an_error_in_its_time() {
    let asked = Instant::now();
    let said = answer(
        Command::new("sort").stdin(Stdio::piped()),
        Duration::from_millis(200),
    );
    assert!(
        said.as_ref()
            .is_err_and(|said| said.contains("gave no answer")),
        "{said:?}"
    );
    assert!(asked.elapsed() < WITHIN, "{:?}", asked.elapsed());
}

/// A row of `tasklist` is read in any language's grouping, its notice says the process has gone, and
/// a row of another process or with no size is an error.
#[test]
fn a_row_of_tasklist_is_read_in_any_language() -> Result<(), String> {
    for size in [
        "12,345 K",
        "12.345 K",
        "12\u{a0}345 K",
        "12\u{fffd}345 K",
        "12345 Ko",
    ] {
        let row = format!("\"larry.exe\",\"77\",\"Console\",\"1\",\"{size}\"\r\n");
        assert_eq!(listed(&row, "77")?, Some(12_345), "{row}");
        assert!(listed(&row, "78").is_err(), "{row}");
    }
    let unsized_row = "\"larry.exe\",\"77\",\"Console\",\"1\",\"N/A\"";
    assert!(listed(unsized_row, "77").is_err());
    assert_eq!(listed("INFO: No tasks are running.\r\n", "77")?, None);
    Ok(())
}

/// A line of `ps` is a time in parts and a size, and anything else is an error.
#[test]
fn a_line_of_ps_is_read_whole_or_refused() -> Result<(), String> {
    for unread in ["", "gone", "1:02", "x 5", "1:02 x"] {
        assert!(read(unread).is_err(), "{unread:?}");
    }
    assert_eq!(read(" 1:02 5\n")?, (62.0, 5));
    Ok(())
}
