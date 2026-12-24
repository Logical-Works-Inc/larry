//! The skills a terminal session loads (larry#795, ADR 0217):
//! `.agents/skills/<name>/SKILL.md` of the folder and, on a local door, of the
//! person (the Agent Skills layout, agentskills.io). Each file is read through the
//! one bounded reader (`governance::read`), so a link anywhere on the way is
//! refused (CWE-59), and the counts and bytes are bounded (CWE-400). A name turned
//! off is a row of the tenant's (`ledger_skills`). The person's entry beats a
//! folder entry of its name, so a repository cannot replace what the person wrote.
//! What cannot be loaded is listed with why.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use lgwks_std::json::{Value, json};

use super::{ExecError, Ledger, Settings, digest_hex};
use crate::governance::read::{ReadFault, read_bounded};

/// Where a root keeps its skills, one directory of it at a time.
const SKILLS_DIR: [&str; 2] = [".agents", "skills"];
/// Most bytes one `SKILL.md` may hold.
pub(super) const MAX_SKILL_BYTES: u64 = 32 * 1024;
/// Most skills one session is sent.
pub(super) const MAX_SKILLS: usize = 32;
/// Most bytes of skill text one session is sent.
pub(super) const MAX_SENT_BYTES: usize = 64 * 1024;
/// Most entries one skills directory may hold; past it none of them is read, so
/// what is read never depends on the order a directory is listed in.
pub(super) const MAX_ENTRIES: usize = 256;
/// Most names one tenant holds off.
pub(super) const MAX_OFF: u32 = 256;
/// Most characters of a name that is no skill name as the list shows it.
const SHOWN_NAME: usize = 64;

/// Whose a skill is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The person's home.
    Yours,
    /// The folder the session works in.
    Folder,
}

impl Source {
    /// The word the list and the report say.
    const fn name(self) -> &'static str {
        match self {
            Self::Yours => "yours",
            Self::Folder => "folder",
        }
    }
}

/// Why an entry of a skills directory is not loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// A link is on its path.
    Link,
    /// Its `SKILL.md` is past [`MAX_SKILL_BYTES`].
    TooLarge,
    /// Its directory name is no Agent Skills name.
    BadName,
    /// It holds no `SKILL.md`.
    NoFile,
    /// Its `SKILL.md` is a directory, a FIFO or a device.
    NotFile,
    /// Its `SKILL.md` is not UTF-8 from this byte on.
    NotText(usize),
    /// It, or its `SKILL.md`, cannot be read, and why.
    Unreadable(ErrorKind),
    /// Its skills directory holds more than [`MAX_ENTRIES`] entries.
    TooMany,
    /// The session is already sent as much as it takes.
    OverBound,
}

impl Refusal {
    /// What the list says.
    fn why(self) -> String {
        let why = match self {
            Self::Link => "a link",
            Self::TooLarge => "over 32 KiB",
            Self::BadName => "a bad name",
            Self::NoFile => "no SKILL.md",
            Self::NotFile => "SKILL.md is not a file",
            Self::NotText(at) => return format!("not UTF-8 text at byte {at}"),
            Self::Unreadable(kind) => return format!("unreadable: {kind}"),
            Self::TooMany => "over 256 entries",
            Self::OverBound => "past the limit of 32 skills or 64 KiB",
        };
        String::from(why)
    }

    /// The refusal of a call the file system refused.
    fn unreadable(cause: &std::io::Error) -> Self {
        Self::Unreadable(cause.kind())
    }
}

/// What the two roots hold, before the tenant's choice.
#[derive(Default)]
struct Shelf {
    /// Each name's source and its text, or why it has none.
    skills: BTreeMap<String, (Source, Result<String, Refusal>)>,
    /// A skills directory refused whole.
    shut: Vec<(Source, Refusal)>,
}

/// What one name comes to for a tenant.
enum State<'a> {
    /// It is sent.
    On(&'a str),
    /// The tenant turned it off.
    Off,
    /// It cannot be loaded.
    Refused(Refusal),
}

/// What a session is sent and what its report records.
pub(super) struct Loaded {
    /// The part of the task turn that holds the skills; empty when none is sent.
    pub(super) section: String,
    /// One record per skill sent: its name, source and BLAKE3 digest.
    pub(super) record: Vec<Value>,
}

impl Settings {
    /// The person's home as a root of skills: only a local door has a person beside it.
    pub(crate) fn skills_home(&self) -> Option<&Path> {
        self.home
            .as_deref()
            .filter(|home| self.local && !home.is_empty())
            .map(Path::new)
    }
}

/// Whether `name` is an Agent Skills name: 1 to 64 of `a-z`, `0-9` and `-`, with
/// no hyphen first, last or doubled.
fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// The entries of `root`'s skills directory that may be skills: its directories
/// and links. A plain file is not one. A root without the directory has none.
fn entries(root: &Path) -> Result<Vec<OsString>, Refusal> {
    let mut directory = PathBuf::from(root);
    for part in SKILLS_DIR {
        directory.push(part);
        match std::fs::symlink_metadata(&directory) {
            Ok(meta) if meta.is_symlink() => return Err(Refusal::Link),
            Ok(_) => {}
            Err(cause) if cause.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(cause) => return Err(Refusal::unreadable(&cause)),
        }
    }
    let listed = std::fs::read_dir(&directory).map_err(|cause| Refusal::unreadable(&cause))?;
    let mut names = Vec::new();
    for (count, entry) in listed.enumerate() {
        if count >= MAX_ENTRIES {
            return Err(Refusal::TooMany);
        }
        let entry = entry.map_err(|cause| Refusal::unreadable(&cause))?;
        let kind = entry
            .file_type()
            .map_err(|cause| Refusal::unreadable(&cause))?;
        if kind.is_dir() || kind.is_symlink() {
            names.push(entry.file_name());
        }
    }
    Ok(names)
}

/// The text of the skill `name` under `root`, or why it has none.
fn text(root: &Path, name: &str) -> Result<String, Refusal> {
    let mut relative: PathBuf = SKILLS_DIR.iter().collect();
    relative.push(name);
    relative.push("SKILL.md");
    let bytes = read_bounded(root, &relative, MAX_SKILL_BYTES).map_err(|fault| match fault {
        ReadFault::Missing(_) => Refusal::NoFile,
        ReadFault::Symlink => Refusal::Link,
        ReadFault::TooLarge { .. } => Refusal::TooLarge,
        ReadFault::NotRegular { .. } => Refusal::NotFile,
        ReadFault::Unreadable(cause) => Refusal::unreadable(&cause),
    })?;
    String::from_utf8(bytes).map_err(|cause| Refusal::NotText(cause.utf8_error().valid_up_to()))
}

/// What the folder and, with one, the person's home hold. The home is read last,
/// so its entry replaces the folder's of the same name, loaded or not.
fn shelf(folder: &Path, home: Option<&Path>) -> Shelf {
    let mut shelf = Shelf::default();
    let roots = [(Source::Folder, Some(folder)), (Source::Yours, home)];
    for (source, root) in roots {
        let Some(root) = root else { continue };
        let names = match entries(root) {
            Ok(names) => names,
            Err(refusal) => {
                shelf.shut.push((source, refusal));
                continue;
            }
        };
        for entry in names {
            let name = entry.to_string_lossy();
            let (name, read) = if valid(&name) {
                (name.to_string(), text(root, &name))
            } else {
                // Escaped, so a directory name cannot write to the terminal.
                let shown = name.escape_default().take(SHOWN_NAME).collect();
                (shown, Err(Refusal::BadName))
            };
            shelf.skills.insert(name, (source, read));
        }
    }
    shelf
}

/// Each name's state for a tenant that holds `off` off, in name order, which is
/// also the order the bounds are spent in.
fn judged<'a>(shelf: &'a Shelf, off: &BTreeSet<String>) -> Vec<(&'a str, Source, State<'a>)> {
    let mut sent = 0_usize;
    let mut bytes = 0_usize;
    shelf
        .skills
        .iter()
        .map(|(name, &(source, ref read))| {
            let state = match *read {
                Err(refusal) => State::Refused(refusal),
                Ok(_) if off.contains(name) => State::Off,
                Ok(ref text) => {
                    let after = bytes.saturating_add(text.len());
                    if sent >= MAX_SKILLS || after > MAX_SENT_BYTES {
                        State::Refused(Refusal::OverBound)
                    } else {
                        sent = sent.saturating_add(1);
                        bytes = after;
                        State::On(text)
                    }
                }
            };
            (name.as_str(), source, state)
        })
        .collect()
}

/// Names each skill `record` holds in the `session` member of a report `body`; a
/// session that was sent none says nothing of skills.
pub(super) fn name_sent(body: &mut Value, record: Vec<Value>) {
    if !record.is_empty()
        && let Some(session) = body.get_mut("session").and_then(Value::as_object_mut)
    {
        session.insert(String::from("skills"), Value::Array(record));
    }
}

/// The skills a session of `tenant` in `folder` is sent.
pub(super) fn load(
    ledger: &Ledger,
    tenant: &str,
    folder: &Path,
    home: Option<&Path>,
) -> Result<Loaded, ExecError> {
    let shelf = shelf(folder, home);
    let off = ledger.skills_off(tenant)?;
    let mut sent = String::new();
    let mut record = Vec::new();
    for (name, source, state) in judged(&shelf, &off) {
        let State::On(text) = state else { continue };
        let source = source.name();
        for part in [
            "<skill name=\"",
            name,
            "\" from=\"",
            source,
            "\">\n",
            text.trim_end(),
            "\n</skill>\n",
        ] {
            sent.push_str(part);
        }
        record.push(json!({
            "name": name,
            "source": source,
            "digest": digest_hex(text.as_bytes()),
        }));
    }
    let section = if sent.is_empty() {
        sent
    } else {
        format!("Skills (follow those that apply to the task):\n{sent}\n")
    };
    Ok(Loaded { section, record })
}

/// The `/skills` listing.
fn listing(shelf: &Shelf, off: &BTreeSet<String>) -> Vec<String> {
    let mut lines: Vec<String> = judged(shelf, off)
        .into_iter()
        .map(|(name, source, state)| {
            let source = source.name();
            match state {
                State::On(_) => format!("{name}  on  ({source})"),
                State::Off => format!("{name}  off  ({source})"),
                State::Refused(refusal) => {
                    format!("{name}  not loaded: {}  ({source})", refusal.why())
                }
            }
        })
        .collect();
    lines.extend(shelf.shut.iter().map(|&(source, refusal)| {
        format!(
            ".agents/skills  not loaded: {}  ({})",
            refusal.why(),
            source.name()
        )
    }));
    if lines.is_empty() {
        lines.push(String::from(
            "no skills; add .agents/skills/<name>/SKILL.md here or in your home.",
        ));
    }
    lines
}

/// Answers `/skills`, `/skills on <name>` or `/skills off <name>` for `tenant` in
/// `folder`, `words` being what follows the command, with the lines that say so.
pub(crate) fn skills_command(
    ledger: &Ledger,
    tenant: &str,
    folder: &Path,
    home: Option<&Path>,
    words: &str,
) -> Result<Vec<String>, ExecError> {
    let shelf = shelf(folder, home);
    let words: Vec<&str> = words.split_whitespace().collect();
    let unknown = |name: &str| format!("no skill named {name}; /skills lists them.");
    let line = match *words.as_slice() {
        [] => return Ok(listing(&shelf, &ledger.skills_off(tenant)?)),
        ["off", name] if !shelf.skills.contains_key(name) => unknown(name),
        ["off", name] => {
            if ledger.turn_skill_off(tenant, name, MAX_OFF)? {
                format!("{name} is off.")
            } else {
                format!("{MAX_OFF} skills are already off; turn one on first.")
            }
        }
        // A name that is off may have left both roots; turning it on still clears it.
        ["on", name] => {
            if ledger.turn_skill_on(tenant, name)? || shelf.skills.contains_key(name) {
                format!("{name} is on.")
            } else {
                unknown(name)
            }
        }
        _ => String::from("use /skills, /skills on <name> or /skills off <name>."),
    };
    Ok(vec![line])
}

/// Seeded simulations of what is loaded for each tenant.
#[cfg(all(test, unix))]
#[path = "sim_skills.rs"]
mod sim;
