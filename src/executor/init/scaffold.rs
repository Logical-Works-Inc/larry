//! What `/init` reads from a folder and the `AGENTS.md` it proposes from it (larry#684). Every
//! line it writes is a fixed word, a command a manifest declares, or a folder name made only of
//! plain characters: no text of the folder reaches the file, which a later agent reads and may
//! run (CWE-74). Manifests and `AGENTS.md` are read through the one bounded reader that follows
//! no link (`crate::governance::read`, CWE-59).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use lgwks_macros::Error;
use lgwks_std::json::{self, Value};

use crate::governance::read::{ReadFault, read_bounded};

/// The file `/init` proposes.
pub(super) const FILE: &str = "AGENTS.md";
/// Longest manifest or `AGENTS.md` read, in bytes.
pub(super) const MAX_READ_BYTES: u64 = 262_144;
/// Most manifests read from one folder; the rest are counted.
pub(super) const MAX_MANIFESTS: usize = 32;

/// The file names of the manifests `/init` reads commands from.
const MANIFESTS: [&str; 6] = [
    "Cargo.toml",
    "package.json",
    "go.mod",
    "Makefile",
    "CMakeLists.txt",
    "pyproject.toml",
];

/// File extensions and the language each names. `.h` is placed by what else the folder holds.
const LANGUAGES: [(&str, &str); 23] = [
    ("c", "C"),
    ("cc", "C++"),
    ("cpp", "C++"),
    ("cxx", "C++"),
    ("hh", "C++"),
    ("hpp", "C++"),
    ("rs", "Rust"),
    ("go", "Go"),
    ("ts", "TypeScript"),
    ("tsx", "TypeScript"),
    ("js", "JavaScript"),
    ("jsx", "JavaScript"),
    ("mjs", "JavaScript"),
    ("cjs", "JavaScript"),
    ("py", "Python"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("swift", "Swift"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("cs", "C#"),
    ("sh", "Shell"),
    ("sql", "SQL"),
];

/// Why `/init` proposed nothing. Each text opens with the file, so the person reads it first.
#[derive(Debug, Error)]
#[non_exhaustive]
pub(super) enum ScaffoldError {
    /// A file `/init` reads, or a folder on its way, is a symbolic link.
    #[error("{0} is a symbolic link; /init follows no link.")]
    Link(String),
    /// A file `/init` reads is a directory, a pipe or a device.
    #[error("{0} is not a regular file; /init reads only files.")]
    NotAFile(String),
    /// A file `/init` reads is past [`MAX_READ_BYTES`].
    #[error("{path} is {bytes} bytes; /init reads at most 262144.")]
    TooLarge {
        /// The file.
        path: String,
        /// Its length.
        bytes: u64,
    },
    /// `AGENTS.md` is not text, so it cannot be added to.
    #[error("AGENTS.md is not UTF-8 text; /init does not rewrite it.")]
    NotText(#[source] std::string::FromUtf8Error),
    /// Git ignores `AGENTS.md` here, so no change to it can be shown.
    #[error("{0} is ignored by git here, so no change to it can be shown.")]
    Ignored(String),
    /// The operating system refused the read.
    #[error("{path} could not be read: {cause}")]
    Unreadable {
        /// The file.
        path: String,
        /// The refusal.
        #[source]
        cause: io::Error,
    },
}

/// What `/init` proposes for one folder.
#[derive(Debug)]
pub(super) struct Scaffold {
    /// The whole `AGENTS.md` after the change, `None` when it already has every section.
    pub(super) proposal: Option<String>,
    /// What was left out and why, one sentence each.
    pub(super) notes: Vec<String>,
}

/// The commands the manifests declare.
#[derive(Default)]
struct Commands {
    /// How to build.
    build: Vec<String>,
    /// How to test.
    test: Vec<String>,
}

/// One folder as `/init` reads it: the reviewed copy and the files in it.
struct Folder<'a> {
    /// The copy's root.
    tree: &'a Path,
    /// The files and links of the copy, relative.
    files: BTreeSet<PathBuf>,
    /// Folders whose Cargo workspace or `CMake` project covers what is beneath them.
    covering: BTreeSet<(&'static str, PathBuf)>,
    /// The commands read so far.
    commands: Commands,
    /// What was left out.
    notes: Vec<String>,
}

/// The bytes of the regular file `relative` under `root`, `None` when there is none.
fn read(root: &Path, relative: &Path) -> Result<Option<Vec<u8>>, ScaffoldError> {
    let path = relative.display().to_string();
    match read_bounded(root, relative, MAX_READ_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(ReadFault::Missing(_)) => Ok(None),
        Err(ReadFault::Symlink) => Err(ScaffoldError::Link(path)),
        Err(ReadFault::NotRegular { .. }) => Err(ScaffoldError::NotAFile(path)),
        Err(ReadFault::TooLarge { bytes }) => Err(ScaffoldError::TooLarge { path, bytes }),
        Err(ReadFault::Unreadable(cause)) => Err(ScaffoldError::Unreadable { path, cause }),
    }
}

/// Whether `name` is made only of characters that mean nothing to a shell or to Markdown.
fn plain(name: &str) -> bool {
    !name.starts_with('-')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

/// `folder` as a command may name it: `Some("")` for the root, `None` for a name that is not
/// plain.
fn command_folder(folder: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for part in folder.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        parts.push(name.to_str().filter(|name| plain(name))?);
    }
    Some(parts.join("/"))
}

/// The languages of `files`, the most files first, then by name.
fn languages<'a>(files: impl IntoIterator<Item = &'a PathBuf>) -> Vec<String> {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut headers = 0_usize;
    for file in files {
        let Some(extension) = file.extension().and_then(|text| text.to_str()) else {
            continue;
        };
        if extension == "h" {
            headers = headers.saturating_add(1);
        }
        if let Some(&(_, language)) = LANGUAGES.iter().find(|entry| entry.0 == extension) {
            let seen = count.entry(language).or_default();
            *seen = seen.saturating_add(1);
        }
    }
    if headers > 0 {
        let owner = if count.contains_key("C++") {
            "C++"
        } else {
            "C"
        };
        let seen = count.entry(owner).or_default();
        *seen = seen.saturating_add(headers);
    }
    let mut ranked: Vec<(&str, usize)> = count.into_iter().collect();
    // A stable sort keeps the map's name order between equal counts.
    ranked.sort_by_key(|&(_, seen)| std::cmp::Reverse(seen));
    ranked
        .into_iter()
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// Whether a Makefile has a rule named `target`.
fn has_target(makefile: &str, target: &str) -> bool {
    makefile.lines().any(|line| {
        matches!(
            line.strip_prefix(target)
                .and_then(|rest| rest.trim_start().strip_prefix(':')),
            Some(rest) if !rest.starts_with('=')
        )
    })
}

/// Whether a line of `text`, its leading space aside, starts with `lead`.
fn has_line(text: &str, lead: &str) -> bool {
    text.lines().any(|line| line.trim_start().starts_with(lead))
}

impl Folder<'_> {
    /// Whether the folder has the file `name` in `folder`.
    fn holds(&self, folder: &Path, name: &str) -> bool {
        self.files.contains(&folder.join(name))
    }

    /// Whether a manifest of `kind` above `folder` already covers it.
    fn covered(&self, kind: &'static str, folder: &Path) -> bool {
        folder
            .ancestors()
            .skip(1)
            .any(|above| self.covering.contains(&(kind, above.to_path_buf())))
    }

    /// The package manager of the `package.json` in `folder`: its lock file, else the root's,
    /// else npm.
    fn manager(&self, folder: &Path) -> &'static str {
        let locks = [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
            ("package-lock.json", "npm"),
        ];
        for at in [folder, Path::new("")] {
            if let Some(&(_, manager)) = locks.iter().find(|lock| self.holds(at, lock.0)) {
                return manager;
            }
        }
        "npm"
    }

    /// The build and test commands the manifest `name` in `folder` declares, as `text` has it.
    fn declared(
        &mut self,
        folder: &Path,
        name: &str,
        text: &str,
    ) -> (Option<String>, Option<String>) {
        match name {
            "Cargo.toml" => {
                if self.covered("cargo", folder) {
                    return (None, None);
                }
                let mut flags = String::new();
                if has_line(text, "[workspace]") || has_line(text, "[workspace.") {
                    self.covering.insert(("cargo", folder.to_path_buf()));
                    flags.push_str(" --workspace");
                }
                if self.holds(folder, "Cargo.lock") {
                    flags.push_str(" --locked");
                }
                (
                    Some(format!("cargo build{flags}")),
                    Some(format!("cargo test{flags}")),
                )
            }
            "package.json" => self.scripts(folder, text),
            "go.mod" => (
                Some(String::from("go build ./...")),
                Some(String::from("go test ./...")),
            ),
            "Makefile" => (
                has_target(text, "build").then(|| String::from("make build")),
                has_target(text, "test").then(|| String::from("make test")),
            ),
            "CMakeLists.txt" => {
                if self.covered("cmake", folder) {
                    return (None, None);
                }
                self.covering.insert(("cmake", folder.to_path_buf()));
                (
                    Some(String::from("cmake -S . -B build && cmake --build build")),
                    has_line(text, "enable_testing(")
                        .then(|| String::from("ctest --test-dir build")),
                )
            }
            _ => (
                has_line(text, "[build-system]").then(|| String::from("python -m build")),
                has_line(text, "[tool.pytest").then(|| String::from("pytest")),
            ),
        }
    }

    /// The `build` and `test` scripts of a `package.json`. The script npm writes into a new
    /// package, which only fails, is no test command.
    fn scripts(&mut self, folder: &Path, text: &str) -> (Option<String>, Option<String>) {
        let manifest = match json::from_str::<Value>(text) {
            Ok(manifest) => manifest,
            Err(cause) => {
                self.notes.push(format!(
                    "{} is not valid JSON, so no command was read from it: {cause}.",
                    folder.join("package.json").display()
                ));
                return (None, None);
            }
        };
        let script = |name: &str| {
            manifest
                .get("scripts")
                .and_then(|scripts| scripts.get(name))
                .and_then(Value::as_str)
        };
        let manager = self.manager(folder);
        (
            script("build").map(|_| format!("{manager} run build")),
            script("test")
                .filter(|body| !body.contains("no test specified"))
                .map(|_| format!("{manager} test")),
        )
    }

    /// Reads every manifest, the shallowest first, so a workspace is known before its members.
    fn manifests(&mut self) -> Result<(), ScaffoldError> {
        let mut found: Vec<(PathBuf, &'static str)> = self
            .files
            .iter()
            .filter_map(|file| {
                let name = file.file_name()?.to_str()?;
                let known = MANIFESTS.iter().find(|manifest| **manifest == name)?;
                Some((file.clone(), *known))
            })
            .collect();
        found.sort_by_key(|entry| (entry.0.components().count(), entry.0.clone()));
        let (mut taken, mut unnamed, mut unread) = (0_usize, 0_usize, 0_usize);
        for (file, name) in found {
            let Some(folder) = file.parent() else {
                continue;
            };
            let Some(prefix) = command_folder(folder) else {
                unnamed = unnamed.saturating_add(1);
                continue;
            };
            if taken >= MAX_MANIFESTS {
                unread = unread.saturating_add(1);
                continue;
            }
            taken = taken.saturating_add(1);
            let Some(bytes) = read(self.tree, &file)? else {
                continue;
            };
            let (build, test) = self.declared(folder, name, &String::from_utf8_lossy(&bytes));
            let place = |command: String| {
                if prefix.is_empty() {
                    command
                } else {
                    format!("cd {prefix} && {command}")
                }
            };
            for (list, command) in [
                (&mut self.commands.build, build),
                (&mut self.commands.test, test),
            ] {
                if let Some(command) = command.map(place)
                    && !list.contains(&command)
                {
                    list.push(command);
                }
            }
        }
        if unnamed > 0 {
            self.notes.push(format!(
                "Manifests left out, in folders whose names no command may carry: {unnamed}."
            ));
        }
        if unread > 0 {
            self.notes.push(format!(
                "Manifests left out, past the first {MAX_MANIFESTS}: {unread}."
            ));
        }
        Ok(())
    }
}

/// One section: its heading, then a line for each of `items`.
fn section(name: &'static str, items: &[String], code: bool) -> (&'static str, String) {
    let mut body = format!("## {name}\n\n");
    if items.is_empty() {
        body.push_str("- none found\n");
    }
    for item in items {
        let line = if code {
            format!("- `{item}`\n")
        } else {
            format!("- {item}\n")
        };
        body.push_str(&line);
    }
    (name, body)
}

/// The heading titles of `text` outside fenced code, lowercase, and the fence left open.
fn headings(text: &str) -> (BTreeSet<String>, Option<&str>) {
    let mut found = BTreeSet::new();
    let mut open: Option<&str> = None;
    for line in text.lines() {
        let line = line.trim_start();
        let marks = |mark: char| line.chars().take_while(|&ch| ch == mark).count();
        let run = marks('`').max(marks('~'));
        if let Some(fence) = open {
            // A fence closes on its own mark, at least as long, with nothing after it.
            if line.starts_with(fence) && line.trim_end().chars().all(|ch| fence.contains(ch)) {
                open = None;
            }
        } else if run >= 3 {
            open = line.get(..run);
        } else if line.starts_with('#') {
            let title = line.trim_start_matches('#').trim().trim_end_matches('#');
            found.insert(title.trim().to_ascii_lowercase());
        }
    }
    (found, open)
}

/// `existing` with each section it has no heading for added at its end, none of its own bytes
/// changed; a new file when there is none; `None` when nothing is missing.
fn merged(existing: Option<&str>, sections: &[(&str, String)]) -> Option<String> {
    let Some(text) = existing else {
        let bodies: Vec<&str> = sections.iter().map(|entry| entry.1.as_str()).collect();
        return Some(format!("# {FILE}\n\n{}", bodies.join("\n")));
    };
    let (present, fence) = headings(text);
    let missing: Vec<&(&str, String)> = sections
        .iter()
        .filter(|entry| !present.contains(&entry.0.to_ascii_lowercase()))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut whole = text.to_owned();
    if !whole.is_empty() && !whole.ends_with('\n') {
        whole.push_str(end);
    }
    if let Some(fence) = fence {
        // Left open, the fence would take the new sections in as code.
        whole.push_str(fence);
        whole.push_str(end);
    }
    for entry in missing {
        if !whole.is_empty() {
            whole.push_str(end);
        }
        whole.push_str(&entry.1.replace('\n', end));
    }
    Some(whole)
}

/// Reads the copy `tree` of the folder `origin` and returns what `/init` proposes. `listed` is
/// every file of the folder and `tracked` those git tracks: commands come from any manifest the
/// copy holds, languages from the tracked files (from all of them when git tracks none).
///
/// # Errors
///
/// [`ScaffoldError`] for a file `/init` has to read and cannot; nothing is proposed then.
pub(super) fn scaffold(
    origin: &Path,
    tree: &Path,
    listed: &[PathBuf],
    tracked: &[PathBuf],
) -> Result<Scaffold, ScaffoldError> {
    let existing = match read(tree, Path::new(FILE))? {
        Some(bytes) => Some(String::from_utf8(bytes).map_err(ScaffoldError::NotText)?),
        None => None,
    };
    // A file the copy left out because git ignores it is not a file that is not there.
    if existing.is_none()
        && let Ok(there) = std::fs::symlink_metadata(origin.join(FILE))
    {
        return Err(if there.is_symlink() {
            ScaffoldError::Link(String::from(FILE))
        } else {
            ScaffoldError::Ignored(String::from(FILE))
        });
    }
    let mut folder = Folder {
        tree,
        // A listed file the person deleted is not in the copy.
        files: listed
            .iter()
            .filter(|file| std::fs::symlink_metadata(tree.join(file)).is_ok())
            .cloned()
            .collect(),
        covering: BTreeSet::new(),
        commands: Commands::default(),
        notes: Vec::new(),
    };
    folder.manifests()?;
    let counted = if tracked.is_empty() { listed } else { tracked };
    // A link is not a source file of its own.
    let sources = counted.iter().filter(
        |file| matches!(std::fs::symlink_metadata(tree.join(file)), Ok(meta) if meta.is_file()),
    );
    let sections = [
        section("Languages", &languages(sources), false),
        section("Build", &folder.commands.build, true),
        section("Test", &folder.commands.test, true),
    ];
    Ok(Scaffold {
        proposal: merged(existing.as_deref(), &sections),
        notes: folder.notes,
    })
}

/// Seeded simulations of the reading rules.
#[cfg(test)]
#[path = "sim_scaffold.rs"]
mod sim;
